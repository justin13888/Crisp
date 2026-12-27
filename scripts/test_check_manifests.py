"""Tests for scripts/check_manifests.py: python3 -m unittest discover -s scripts"""

from __future__ import annotations

import copy
import re
import subprocess
import unittest
from pathlib import Path
from typing import Any
from unittest import mock

import check_manifests as gate

HOST = "crisp.example.com"
# The API groups in deploy/ that Kubernetes does not have built in.
CRD_GROUPS = {
    "barmancloud.cnpg.io",
    "gateway.networking.k8s.io",
    "monitoring.coreos.com",
    "postgresql.cnpg.io",
    "traefik.io",
}


def _deployment(name: str) -> dict[str, Any]:
    container = {
        "name": name,
        "image": f"registry.example:5000/{name}:1.2.3",
        "envFrom": [{"configMapRef": {"name": "config"}}],
        "ports": [{"name": "http", "containerPort": 8080}],
        "securityContext": {
            "allowPrivilegeEscalation": False,
            "readOnlyRootFilesystem": True,
            "capabilities": {"drop": ["ALL"]},
        },
    }
    pod = {
        "securityContext": {
            "runAsNonRoot": True,
            "runAsUser": 101,
            "seccompProfile": {"type": "RuntimeDefault"},
        },
        "containers": [container],
    }
    return {
        "kind": "Deployment",
        "metadata": {"name": name},
        "spec": {"template": {"spec": pod}},
    }


def _service(name: str) -> dict[str, Any]:
    ports = [{"name": "http", "port": 80, "targetPort": "http"}]
    return {"kind": "Service", "metadata": {"name": name}, "spec": {"ports": ports}}


def _policy(name: str) -> dict[str, Any]:
    selector = {"matchLabels": {"app.kubernetes.io/name": name}}
    return {
        "kind": "NetworkPolicy",
        "metadata": {"name": name},
        "spec": {"podSelector": selector, "policyTypes": ["Ingress"]},
    }


def _path(path: str, service: str) -> dict[str, Any]:
    return {"path": path, "backend": {"service": {"name": service, "port": {"name": "http"}}}}


def _good() -> dict[str, dict[str, Any]]:
    """A deployment with nothing wrong, by a short name for each resource."""
    paths = [_path("/api", "crisp-server"), _path("/", "crisp-web")]
    data = {
        "CRISP_READ_ACCESS": "accounts",
        "CRISP_OIDC_ISSUER": "https://id.example.com",
        "CRISP_OIDC_CLIENT_ID": "crisp",
        "CRISP_OIDC_REDIRECT_URL": f"https://{HOST}/api/v1/auth/oidc/callback",
    }
    return {
        "server": _deployment("crisp-server"),
        "web": _deployment("crisp-web"),
        "server service": _service("crisp-server"),
        "web service": _service("crisp-web"),
        "server policy": _policy("crisp-server"),
        "web policy": _policy("crisp-web"),
        "config": {"kind": "ConfigMap", "metadata": {"name": "config"}, "data": data},
        "ingress": {
            "kind": "Ingress",
            "metadata": {"name": "crisp"},
            "spec": {
                "tls": [{"hosts": [HOST]}],
                "rules": [{"host": HOST, "http": {"paths": paths}}],
            },
        },
    }


class Violations(unittest.TestCase):
    def setUp(self) -> None:
        self.resources = copy.deepcopy(_good())

    def assert_only(self, *expected: str) -> None:
        """Exactly one violation per expected text."""
        found = gate.violations(list(self.resources.values()))
        self.assertEqual(len(found), len(expected), found)
        for text, violation in zip(expected, found, strict=True):
            self.assertIn(text, violation)

    def pod(self) -> dict[str, Any]:
        return self.resources["server"]["spec"]["template"]["spec"]

    def test_a_good_deployment_passes(self) -> None:
        self.assert_only()

    def test_a_secret_is_refused_as_a_resource_and_as_a_setting(self) -> None:
        self.resources["secret"] = {"kind": "Secret", "metadata": {"name": "leak"}}
        self.resources["config"]["data"]["CRISP_PLATFORM_SEED"] = "07"
        self.assert_only("Secret leak", "CRISP_PLATFORM_SEED: a secret")

    def test_a_config_map_may_name_a_secret_s_file_or_default_it_to_empty(self) -> None:
        data = self.resources["config"]["data"]
        data["CRISP_PLATFORM_SEED_FILE"] = "/run/secrets/crisp/CRISP_PLATFORM_SEED"
        data["CRISP_PLATFORM_RETIRED_SEEDS"] = ""
        self.assert_only()
        data["CRISP_PLATFORM_RETIRED_SEEDS"] = "07@1"
        other = {"kind": "ConfigMap", "metadata": {"name": "other"}}
        self.resources["other"] = {**other, "data": {"CRISP_PLATFORM_RETIRED_SEEDS": ""}}
        self.assert_only("CRISP_PLATFORM_RETIRED_SEEDS: a secret")

    def test_a_secret_in_the_environment_is_refused(self) -> None:
        container = self.pod()["containers"][0]
        container["envFrom"].append({"secretRef": {"name": "crisp-server"}})
        self.assert_only("has a secret in its environment")
        container["envFrom"].pop()
        reference = {"secretKeyRef": {"name": "crisp-server", "key": "k"}}
        container["env"] = [{"name": "K", "valueFrom": reference}]
        self.assert_only("has a secret in its environment")

    def test_a_secret_written_into_the_environment_is_refused(self) -> None:
        variable = {"name": "CRISP_OIDC_CLIENT_KEY", "value": "07"}
        self.pod()["containers"][0]["env"] = [variable]
        self.assert_only("has a secret in its environment")
        variable["name"] = "CRISP_PLATFORM_SEED"
        self.assert_only("has a secret in its environment")
        variable["value"] = ""
        self.assert_only()
        variable["name"] = "CRISP_PLATFORM_SEED_FILE"
        variable["value"] = "/run/secrets/crisp/CRISP_PLATFORM_SEED"
        self.assert_only()

    def test_a_secret_is_mounted_read_only_over_its_defaults(self) -> None:
        sources = [{"configMap": {"name": "config"}}, {"secret": {"name": "crisp-server"}}]
        self.pod()["volumes"] = [{"name": "secrets", "projected": {"sources": sources}}]
        mount = {"name": "secrets", "mountPath": "/run/secrets/crisp", "readOnly": True}
        self.pod()["containers"][0]["volumeMounts"] = [mount]
        self.assert_only()
        del mount["readOnly"]
        self.assert_only("mounts secrets writable")
        mount["readOnly"] = True
        sources.reverse()
        self.assert_only("may replace a Secret's files")
        sources.reverse()
        sources[0]["configMap"]["name"] = "absent"
        self.assert_only("secrets: ConfigMap absent is not rendered")

    def test_the_operator_s_database_is_reached_over_tls(self) -> None:
        volume = {"name": "database", "secret": {"secretName": "crisp-db-app"}}
        self.pod()["volumes"] = [volume]
        self.assert_only("without TLS")
        env = [{"name": "PGSSLMODE", "value": "prefer"}]
        self.pod()["containers"][0]["env"] = env
        self.assert_only("without TLS")
        env[0]["value"] = "require"
        self.assert_only()

    def test_root_is_refused_however_it_is_reached(self) -> None:
        self.pod()["securityContext"]["runAsUser"] = 0
        self.assert_only("may run as root")
        self.pod()["securityContext"]["runAsUser"] = 101
        self.pod()["containers"][0]["securityContext"]["runAsNonRoot"] = False
        self.assert_only("may run as root")

    def test_hardening_is_required(self) -> None:
        self.pod()["containers"][0]["securityContext"] = {}
        self.assert_only("privileges", "writable root", "capabilities")
        self.resources = _good()
        del self.pod()["securityContext"]["seccompProfile"]
        self.assert_only("seccomp")

    def test_an_init_container_is_held_to_the_same(self) -> None:
        init = copy.deepcopy(self.pod()["containers"][0])
        init["image"] = "crisp-server"
        self.pod()["initContainers"] = [init]
        self.assert_only("not a pinned release")

    def test_images_are_pinned(self) -> None:
        for image in ("registry.example:5000/crisp", "crisp:latest"):
            self.pod()["containers"][0]["image"] = image
            self.assert_only("not a pinned release")

    def test_the_node_is_not_a_way_in(self) -> None:
        self.pod()["hostNetwork"] = True
        self.pod()["containers"][0]["ports"][0]["hostPort"] = 8080
        self.resources["web service"]["spec"]["type"] = "NodePort"
        self.assert_only("host's network", "on its node", "without the ingress")

    def test_the_metrics_port_is_on_no_service_or_route(self) -> None:
        metrics = {"name": "metrics", "port": 9464, "targetPort": "metrics"}
        self.resources["server service"]["spec"]["ports"].append(metrics)
        self.assert_only("other than http")
        self.resources = _good()
        path = self.resources["ingress"]["spec"]["rules"][0]["http"]["paths"][0]
        path["backend"]["service"]["port"] = {"name": "metrics"}
        self.assert_only("no port metrics")

    def test_the_metrics_port_opens_only_to_a_scraper(self) -> None:
        rule = {"from": [{"namespaceSelector": {}}], "ports": [{"port": "metrics"}]}
        self.resources["server policy"]["spec"]["ingress"] = [rule]
        self.assert_only("opens the metrics port")
        self.resources["monitor"] = {"kind": "PodMonitor", "metadata": {"name": "m"}}
        self.assert_only()
        rule["ports"].append({"port": "http"})
        self.assert_only("opens the metrics port")

    def test_a_policy_names_its_peers_and_ports(self) -> None:
        self.resources["server policy"]["spec"]["ingress"] = [{"ports": [{"port": "http"}]}]
        self.assert_only("any peer or any port")
        self.resources["server policy"]["spec"]["ingress"] = [{"from": [{"podSelector": {}}]}]
        self.assert_only("any peer or any port")

    def test_each_app_is_isolated(self) -> None:
        del self.resources["web policy"]
        self.assert_only("crisp-web: no NetworkPolicy")

    def test_the_api_and_the_app_go_to_their_services(self) -> None:
        paths = self.resources["ingress"]["spec"]["rules"][0]["http"]["paths"]
        paths[0]["path"], paths[1]["path"] = paths[1]["path"], paths[0]["path"]
        self.assert_only("/api must go to crisp-server")

    def test_an_http_route_is_read_like_an_ingress(self) -> None:
        del self.resources["ingress"]
        match = [{"path": {"type": "PathPrefix", "value": "/api"}}]
        self.resources["route"] = {
            "kind": "HTTPRoute",
            "metadata": {"name": "crisp"},
            "spec": {
                "hostnames": ["other.example.com"],
                "rules": [
                    {"matches": match, "backendRefs": [{"name": "crisp-server", "port": 9464}]}
                ],
            },
        }
        self.assert_only("no port 9464", "/api must go to", "other.example.com: routed")

    def test_it_is_private(self) -> None:
        data = self.resources["config"]["data"]
        data["CRISP_READ_ACCESS"] = "public"
        data["CRISP_OIDC_ISSUER"] = ""
        self.assert_only("anyone may read", "CRISP_OIDC_ISSUER: not set")

    def test_every_hostname_is_the_redirect_url_s(self) -> None:
        self.resources["ingress"]["spec"]["tls"][0]["hosts"] = ["old.example.com"]
        self.assert_only("old.example.com: routed")

    def test_a_config_map_must_be_rendered_under_the_name_used(self) -> None:
        self.resources["config"]["metadata"]["name"] = "config-abc123"
        self.assert_only("ConfigMap config is not rendered", "ConfigMap config is not rendered")


class Combinations(unittest.TestCase):
    def test_each_choice_is_combined_with_every_other(self) -> None:
        combinations = list(gate.combinations())
        self.assertEqual(len(combinations), 16)
        self.assertEqual(len(set(combinations)), 16)
        self.assertIn((), combinations)
        self.assertIn(("cloudnative-pg", "gateway-api", "pod-monitor"), combinations)
        for combination in combinations:
            self.assertFalse({"ingress-traefik", "gateway-api"} <= set(combination))
            # The Gateway patches the route, so it must come after it.
            if "gateway" in combination:
                self.assertLess(combination.index("gateway-api"), combination.index("gateway"))

    def test_no_component_is_left_out(self) -> None:
        named = {name for combination in gate.combinations() for name in combination}
        present = {path.name for path in (gate.REPO_ROOT / "deploy/components").iterdir()}
        self.assertEqual(named, present)

    def test_no_example_is_left_out(self) -> None:
        overlays = (gate.REPO_ROOT / "deploy/overlays").glob("example*")
        self.assertEqual(set(gate.EXAMPLES), {f"overlays/{path.name}" for path in overlays})


def _groups_in_deploy() -> set[str]:
    """The API group of every resource in deploy/, "v1" for the core group."""
    deploy = gate.REPO_ROOT / "deploy"
    return {
        group
        for part in ("base", "components", *gate.EXAMPLES)
        for path in (deploy / part).rglob("*.yaml")
        if path.name != "kustomization.yaml"
        for group in re.findall(r"^apiVersion: *([^/\s]+)", path.read_text(), re.MULTILINE)
    }


class SchemaLocations(unittest.TestCase):
    def test_every_built_in_group_is_looked_up_in_the_kubernetes_catalogue(self) -> None:
        condition = re.match(r".*?{{if eq \.Group ([^}]*)}}", gate.SCHEMA_LOCATIONS[0])
        assert condition is not None
        built_in = set(re.findall(r'"([^"]+)"', condition[1]))
        # A new group fails here until it is listed there or in CRD_GROUPS.
        self.assertEqual(_groups_in_deploy() - CRD_GROUPS, built_in)


class Validation(unittest.TestCase):
    def validate(self, *results: tuple[int, str]) -> list[list[str]]:
        """The commands run, when each ends with the status and output given."""
        done = [subprocess.CompletedProcess([], code, out, "") for code, out in results]
        tools = gate.Tools("engine", Path("/deploy"), Path("/kept"))
        with mock.patch.object(subprocess, "run", side_effect=done) as run:
            tools.validate("manifests")
        return [call.args[0] for call in run.call_args_list]

    def test_every_run_shares_the_fetched_schemas(self) -> None:
        good = (0, "Summary: 1 resource found - Valid: 1, Skipped: 0")
        commands = self.validate(good, good)
        self.assertEqual(len(commands), len(gate.KUBERNETES_VERSIONS))
        for command in commands:
            self.assertIn("/kept:/schemas:z", command)
            self.assertEqual(command[command.index("-cache") + 1], "/schemas")

    def test_a_failed_or_partial_validation_is_refused(self) -> None:
        for result in ((1, "invalid"), (0, "Summary: 1 resource found - Skipped: 1")):
            with self.assertRaises(RuntimeError):
                self.validate(result)


if __name__ == "__main__":
    unittest.main()
