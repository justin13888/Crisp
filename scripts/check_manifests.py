#!/usr/bin/env python3
"""Renders and validates the Kubernetes manifests in ``deploy/``.

Every supported combination of components, the example overlays, and any
overlay named on the command line is rendered with Kustomize, validated
against the Kubernetes and CRD schemas with kubeconform, and held to the rules
in ``violations`` that no schema states. All tools run in containers, so only
Podman or Docker and network access (for the schemas) are needed.

    just manifests-check [deploy/overlays/mine ...]

``CONTAINER_ENGINE`` picks podman (the default) or docker.
"""

from __future__ import annotations

import itertools
import json
import os
import re
import shutil
import subprocess
import sys
import tempfile
from collections.abc import Iterator, Sequence
from pathlib import Path
from typing import Any
from urllib.parse import urlsplit

KUSTOMIZE = "registry.k8s.io/kustomize/kustomize:v5.8.3"
KUBECONFORM = "ghcr.io/yannh/kubeconform:v0.8.0"
YQ = "docker.io/mikefarah/yq:4.55.1"

# The oldest supported Kubernetes (the preStop sleep action) and a recent one.
KUBERNETES_VERSIONS = ("1.30.0", "1.38.0")
# Commits, so a schema change upstream never changes a result here.
KUBERNETES_SCHEMAS = (
    "yannh/kubernetes-json-schema/d1c4696e4196b30341bd6831f1eaead0585ce936/"
    "{{.NormalizedKubernetesVersion}}-standalone{{.StrictSuffix}}/"
    "{{.ResourceKind}}{{.KindSuffix}}"
)
CRD_SCHEMAS = (
    "datreeio/CRDs-catalog/949aa8790a8382b195262b7b0655f7c91989fb62/"
    "{{.Group}}/{{.ResourceKind}}_{{.ResourceAPIVersion}}"
)
# Where each kind is looked for, in order. The first names the right catalogue
# for everything in deploy/, because kubeconform caches no failed lookup; the
# second is for an overlay that uses another built-in group. kubeconform takes
# a location for a URL template only if it starts with "http" and ends in
# "json", so neither end can be inside the condition.
SCHEMA_LOCATIONS = tuple(
    f"https://raw.githubusercontent.com/{path}.json"
    for path in (
        '{{if eq .Group "v1" "apps" "networking.k8s.io"}}'
        + KUBERNETES_SCHEMAS
        + "{{else}}"
        + CRD_SCHEMAS
        + "{{end}}",
        KUBERNETES_SCHEMAS,
    )
)

REPO_ROOT = Path(__file__).resolve().parent.parent
EXAMPLES = ("overlays/example", "overlays/example-gateway")

DATABASES = ((), ("cloudnative-pg",))
WAYS_IN = ((), ("ingress-traefik",), ("gateway-api",), ("gateway-api", "gateway"))
MONITORING = ((), ("pod-monitor",))

# A resource as Kustomize renders it.
Resource = dict[str, Any]


def combinations() -> Iterator[tuple[str, ...]]:
    """Every supported set of components."""
    for parts in itertools.product(DATABASES, WAYS_IN, MONITORING):
        yield tuple(itertools.chain(*parts))


# --- The rules ---


def _kind(resources: Sequence[Resource], kind: str) -> list[Resource]:
    return [resource for resource in resources if resource["kind"] == kind]


def _pod_violations(deployment: Resource) -> Iterator[str]:
    name = deployment["metadata"]["name"]
    pod = deployment["spec"]["template"]["spec"]
    context = pod.get("securityContext", {})
    if pod.get("hostNetwork"):
        yield f"{name}: uses the host's network"
    for container in pod["containers"] + pod.get("initContainers", []):
        label = f"{name}/{container['name']}"
        own = {**context, **container.get("securityContext", {})}
        if own.get("runAsNonRoot") is not True or not own.get("runAsUser"):
            yield f"{label}: may run as root"
        if own.get("allowPrivilegeEscalation") is not False or own.get("privileged"):
            yield f"{label}: may gain privileges"
        if own.get("readOnlyRootFilesystem") is not True:
            yield f"{label}: has a writable root filesystem"
        if own.get("capabilities", {}).get("drop") != ["ALL"]:
            yield f"{label}: keeps capabilities"
        if own.get("seccompProfile", {}).get("type") != "RuntimeDefault":
            yield f"{label}: has no seccomp profile"
        tag = container["image"].rpartition("/")[2].partition(":")[2]
        if tag in ("", "latest"):
            yield f"{label}: {container['image']} is not a pinned release"
        if any("hostPort" in port for port in container.get("ports", [])):
            yield f"{label}: publishes a port on its node"


def _backends(resources: Sequence[Resource]) -> Iterator[tuple[str, str, Any]]:
    """What is routed to from outside: (path, Service, port name or number)."""
    for ingress in _kind(resources, "Ingress"):
        for rule in ingress["spec"]["rules"]:
            for path in rule["http"]["paths"]:
                service = path["backend"]["service"]
                port = service["port"]
                yield path["path"], service["name"], port.get("name", port.get("number"))
    for route in _kind(resources, "HTTPRoute"):
        for rule in route["spec"]["rules"]:
            for match, backend in itertools.product(rule["matches"], rule["backendRefs"]):
                yield match["path"]["value"], backend["name"], backend["port"]


def _exposure_violations(resources: Sequence[Resource]) -> Iterator[str]:
    services = {service["metadata"]["name"]: service for service in _kind(resources, "Service")}
    for name, service in services.items():
        if service["spec"].get("type", "ClusterIP") != "ClusterIP":
            yield f"Service {name}: is reachable without the ingress"
        for port in service["spec"]["ports"]:
            if port.get("targetPort") != "http":
                yield f"Service {name}: carries a port other than http"
    routes = {}
    for path, name, wanted in _backends(resources):
        routes[path] = name
        ports = services.get(name, {}).get("spec", {}).get("ports", [])
        if not any(wanted in (port["name"], port["port"]) for port in ports):
            yield f"route {path}: Service {name} has no port {wanted}"
    if routes and routes != {"/api": "crisp-server", "/": "crisp-web"}:
        yield f"routes: /api must go to crisp-server and / to crisp-web, not {routes}"


def _network_violations(resources: Sequence[Resource]) -> Iterator[str]:
    policies = _kind(resources, "NetworkPolicy")
    isolated = {
        policy["spec"]["podSelector"].get("matchLabels", {}).get("app.kubernetes.io/name")
        for policy in policies
        if "Ingress" in policy["spec"]["policyTypes"]
    }
    for deployment in _kind(resources, "Deployment"):
        name = deployment["metadata"]["name"]
        if name not in isolated:
            yield f"{name}: no NetworkPolicy isolates it"
    monitored = bool(_kind(resources, "PodMonitor"))
    for policy in policies:
        name = policy["metadata"]["name"]
        for rule in policy["spec"].get("ingress", []):
            if not rule.get("from") or not rule.get("ports"):
                yield f"NetworkPolicy {name}: admits any peer or any port"
            ports = [port.get("port") for port in rule.get("ports", [])]
            if "metrics" in ports or 9464 in ports:
                if not monitored or len(ports) > 1:
                    yield f"NetworkPolicy {name}: opens the metrics port to more than the scraper"


def _hostnames(resources: Sequence[Resource]) -> Iterator[str]:
    """Every public hostname the resources are routed under."""
    for ingress in _kind(resources, "Ingress"):
        yield from (rule["host"] for rule in ingress["spec"]["rules"])
        for tls in ingress["spec"].get("tls", []):
            yield from tls["hosts"]
    for route in _kind(resources, "HTTPRoute"):
        yield from route["spec"]["hostnames"]
    for gateway in _kind(resources, "Gateway"):
        yield from (listener["hostname"] for listener in gateway["spec"]["listeners"])


def _holds_secret(name: str, value: str) -> bool:
    """Whether a setting's own value is a secret, judged by its name."""
    # A path is no secret, and an empty value is only the default for a key the
    # Secret may leave out.
    if not value or name.endswith("_FILE"):
        return False
    return re.search(r"SECRET|SEED|PASSWORD|DATABASE_URL|CLIENT_KEY", name) is not None


def _privacy_violations(resources: Sequence[Resource]) -> Iterator[str]:
    settings: dict[str, str] = {}
    for config in _kind(resources, "ConfigMap"):
        data = config.get("data", {})
        settings.update(data)
        for name, value in data.items():
            if _holds_secret(name, value):
                yield f"{name}: a secret in a ConfigMap"
    if settings.get("CRISP_READ_ACCESS") != "accounts":
        yield "CRISP_READ_ACCESS: anyone may read"
    for name in ("CRISP_OIDC_ISSUER", "CRISP_OIDC_CLIENT_ID", "CRISP_OIDC_REDIRECT_URL"):
        if not settings.get(name):
            yield f"{name}: not set, so sign-in does not go through the provider"
    public = urlsplit(settings.get("CRISP_OIDC_REDIRECT_URL", "")).hostname
    for host in sorted(set(_hostnames(resources))):
        if host != public:
            yield f"{host}: routed, but CRISP_OIDC_REDIRECT_URL names {public}"


def _sources(volume: Resource) -> list[Resource]:
    """What a volume's files come from, in the order they are written."""
    return volume.get("projected", {}).get("sources", [volume])


def _secret_violations(resources: Sequence[Resource]) -> Iterator[str]:
    """Secrets reach a pod only as read-only files."""
    for deployment in _kind(resources, "Deployment"):
        name = deployment["metadata"]["name"]
        pod = deployment["spec"]["template"]["spec"]
        secret_volumes = set()
        operator_database = False
        for volume in pod.get("volumes", []):
            kinds = ["secret" if "secret" in source else "other" for source in _sources(volume)]
            if "secret" in kinds:
                secret_volumes.add(volume["name"])
                if kinds[-1] != "secret":
                    yield f"{name}: volume {volume['name']} may replace a Secret's files"
            operator_database |= volume.get("secret", {}).get("secretName") == "crisp-db-app"
        for container in pod["containers"] + pod.get("initContainers", []):
            label = f"{name}/{container['name']}"
            env = container.get("env", [])
            if any("secretRef" in source for source in container.get("envFrom", [])) or any(
                "secretKeyRef" in variable.get("valueFrom", {})
                or _holds_secret(variable["name"], variable.get("value", ""))
                for variable in env
            ):
                yield f"{label}: has a secret in its environment"
            for mount in container.get("volumeMounts", []):
                if mount["name"] in secret_volumes and mount.get("readOnly") is not True:
                    yield f"{label}: mounts {mount['name']} writable"
            # The URL CloudNativePG writes does not ask for TLS by itself.
            if operator_database and {"name": "PGSSLMODE", "value": "require"} not in env:
                yield f"{label}: may reach its database without TLS"


def _reference_violations(resources: Sequence[Resource]) -> Iterator[str]:
    configs = {config["metadata"]["name"] for config in _kind(resources, "ConfigMap")}
    for deployment in _kind(resources, "Deployment"):
        pod = deployment["spec"]["template"]["spec"]
        used = [
            (container["name"], source.get("configMapRef", {}).get("name"))
            for container in pod["containers"]
            for source in container.get("envFrom", [])
        ]
        used += [
            (volume["name"], source.get("configMap", {}).get("name"))
            for volume in pod.get("volumes", [])
            for source in _sources(volume)
        ]
        for user, name in used:
            if name is not None and name not in configs:
                yield f"{user}: ConfigMap {name} is not rendered"


def violations(resources: Sequence[Resource]) -> list[str]:
    """What is wrong with one rendered deployment, beyond its schemas."""
    found = [f"Secret {s['metadata']['name']}: rendered" for s in _kind(resources, "Secret")]
    for deployment in _kind(resources, "Deployment"):
        found.extend(_pod_violations(deployment))
    for rule in (
        _exposure_violations,
        _network_violations,
        _privacy_violations,
        _secret_violations,
        _reference_violations,
    ):
        found.extend(rule(resources))
    return found


# --- The tools ---


class Tools:
    """The containerised tools, over a copy of ``deploy/``.

    Every validation shares the schemas in ``schemas``, an existing directory:
    fetching them again for each deployment is hundreds of requests, which the
    host may refuse.
    """

    def __init__(self, engine: str, deploy: Path, schemas: Path) -> None:
        self._engine = engine
        self._deploy = deploy
        self._schemas = schemas

    def _run(self, image: str, *args: str, stdin: str = "", volume: str = "") -> str:
        volumes = ["-v", volume] if volume else []
        command = [self._engine, "run", "--rm", "-i", *volumes, image, *args]
        done = subprocess.run(command, input=stdin, capture_output=True, text=True, check=False)
        if done.returncode != 0:
            raise RuntimeError(f"{image} failed:\n{done.stdout}{done.stderr}".rstrip())
        return done.stdout

    def render(self, directory: str) -> str:
        """The manifests of the kustomization in ``directory``, as YAML."""
        volume = f"{self._deploy}:/deploy:ro,z"
        return self._run(KUSTOMIZE, "build", f"/deploy/{directory}", volume=volume)

    def validate(self, manifests: str) -> None:
        """Raises unless every resource matches its schema."""
        locations = [arg for place in SCHEMA_LOCATIONS for arg in ("-schema-location", place)]
        cache = f"{self._schemas}:/schemas:z"
        for version in KUBERNETES_VERSIONS:
            options = ["-strict", "-summary", "-cache", "/schemas", "-kubernetes-version", version]
            summary = self._run(
                KUBECONFORM, *options, *locations, "-", stdin=manifests, volume=cache
            )
            if "Skipped: 0" not in summary or summary.startswith("Summary: 0 "):
                raise RuntimeError(f"{KUBECONFORM} did not check everything: {summary}")

    def parse(self, manifests: str) -> list[Resource]:
        """The resources in a YAML stream."""
        documents = self._run(YQ, "-o=json", "-I=0", ".", stdin=manifests)
        return [json.loads(line) for line in documents.splitlines() if line != "null"]


def write_combination(deploy: Path, components: Sequence[str]) -> str:
    """Writes the overlay of ``components``; its directory under ``deploy``."""
    directory = "combinations/" + ("+".join(components) or "base")
    (deploy / directory).mkdir(parents=True)
    kustomization = {
        "apiVersion": "kustomize.config.k8s.io/v1beta1",
        "kind": "Kustomization",
        "resources": ["../../base"],
        "components": [f"../../components/{name}" for name in components],
    }
    # JSON is YAML.
    (deploy / directory / "kustomization.yaml").write_text(json.dumps(kustomization))
    return directory


def main(overlays: Sequence[str]) -> int:
    """Checks every deployment; the exit status."""
    engine = os.environ.get("CONTAINER_ENGINE", "podman")
    source = REPO_ROOT / "deploy"
    for overlay in overlays:
        if not Path(overlay).resolve().is_relative_to(source):
            sys.exit(f"{overlay} is not under {source}")
    named = [str(Path(overlay).resolve().relative_to(source)) for overlay in overlays]
    failures = 0
    with tempfile.TemporaryDirectory() as scratch:
        deploy = Path(scratch) / "deploy"
        shutil.copytree(source, deploy)
        # TemporaryDirectory is 0700, which a non-root container user cannot enter.
        Path(scratch).chmod(0o755)
        schemas = Path(scratch) / "schemas"
        schemas.mkdir()
        tools = Tools(engine, deploy, schemas)
        directories = [write_combination(deploy, components) for components in combinations()]
        for directory in [*directories, *EXAMPLES, *named]:
            try:
                manifests = tools.render(directory)
                tools.validate(manifests)
                found = violations(tools.parse(manifests))
            except RuntimeError as error:
                found = [str(error)]
            print(f"{'FAIL' if found else 'ok  '}  {directory}")
            for violation in found:
                print(f"        {violation}")
            failures += bool(found)
    if failures:
        print(f"{failures} deployment(s) failed", file=sys.stderr)
    return 1 if failures else 0


if __name__ == "__main__":
    sys.exit(main(sys.argv[1:]))
