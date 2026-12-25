// The smoke test's OpenID Connect provider, run by Bun in a container beside
// the server (scripts/smoke.sh). It signs with Ed25519, checks what a real
// provider checks (client secret, redirect URL, PKCE, single-use codes), and
// logs in whoever `login_hint` names without a password, provided the user
// exists. `POST /end-session?sub=…` ends that user's sessions here and tells
// the server so through its back-channel logout URL.
//
// server/tests/oidc covers what a broken or hostile provider may send.
import { createHash, generateKeyPairSync, randomUUID, sign } from "node:crypto";

const { PORT, ISSUER, CLIENT_ID, CLIENT_SECRET, REDIRECT_URL, LOGOUT_URL } =
	process.env;
const USERS = new Set(["cook"]);

const { publicKey, privateKey } = generateKeyPairSync("ed25519");
const jwk = {
	...publicKey.export({ format: "jwk" }),
	alg: "EdDSA",
	use: "sig",
	kid: randomUUID(),
};
/** Authorization codes not yet exchanged. */
const grants = new Map();
/** Each user's session id. */
const sessions = new Map();

const now = () => Math.floor(Date.now() / 1000);

function jwt(typ, claims) {
	const message = [{ alg: "EdDSA", kid: jwk.kid, typ }, claims]
		.map((part) => Buffer.from(JSON.stringify(part)).toString("base64url"))
		.join(".");
	const signature = sign(null, Buffer.from(message), privateKey);
	return `${message}.${signature.toString("base64url")}`;
}

/** The claims both kinds of token carry. */
function claims(sub) {
	return {
		iss: ISSUER,
		aud: CLIENT_ID,
		sub,
		sid: sessions.get(sub),
		iat: now(),
		exp: now() + 120,
	};
}

/** The login page, as a user who is let in or turned away at once. */
function authorize(query) {
	const expected = {
		response_type: "code",
		client_id: CLIENT_ID,
		redirect_uri: REDIRECT_URL,
		code_challenge_method: "S256",
	};
	for (const [name, value] of Object.entries(expected)) {
		if (query.get(name) !== value) {
			return new Response(`${name} is not ${value}`, { status: 400 });
		}
	}
	const back = new URL(REDIRECT_URL);
	back.searchParams.set("state", query.get("state"));
	const sub = query.get("login_hint");
	if (USERS.has(sub)) {
		if (!sessions.has(sub)) sessions.set(sub, randomUUID());
		const code = randomUUID();
		grants.set(code, {
			challenge: query.get("code_challenge"),
			claims: { ...claims(sub), nonce: query.get("nonce") },
		});
		back.searchParams.set("code", code);
	} else {
		back.searchParams.set("error", "access_denied");
	}
	return Response.redirect(back.href, 302);
}

/** Exchanges a code for tokens. */
async function token(request) {
	const credentials = Buffer.from(`${CLIENT_ID}:${CLIENT_SECRET}`);
	const basic = `Basic ${credentials.toString("base64")}`;
	if (request.headers.get("authorization") !== basic) {
		return Response.json({ error: "invalid_client" }, { status: 401 });
	}
	const form = new URLSearchParams(await request.text());
	const grant = grants.get(form.get("code"));
	grants.delete(form.get("code"));
	const challenge = createHash("sha256")
		.update(form.get("code_verifier") ?? "")
		.digest("base64url");
	if (
		grant?.challenge !== challenge ||
		form.get("redirect_uri") !== REDIRECT_URL
	) {
		return Response.json({ error: "invalid_grant" }, { status: 400 });
	}
	return Response.json({
		access_token: randomUUID(),
		token_type: "Bearer",
		expires_in: 120,
		id_token: jwt("JWT", grant.claims),
	});
}

/** Logs `sub` out here and at the server; answers with the server's status. */
async function endSession(sub) {
	const logout = {
		...claims(sub),
		jti: randomUUID(),
		events: { "http://schemas.openid.net/event/backchannel-logout": {} },
	};
	sessions.delete(sub);
	const answer = await fetch(LOGOUT_URL, {
		method: "POST",
		body: new URLSearchParams({ logout_token: jwt("logout+jwt", logout) }),
	});
	return new Response(await answer.text(), { status: answer.status });
}

const discovery = {
	issuer: ISSUER,
	authorization_endpoint: `${ISSUER}/authorize`,
	token_endpoint: `${ISSUER}/token`,
	jwks_uri: `${ISSUER}/keys`,
	response_types_supported: ["code"],
	subject_types_supported: ["public"],
	id_token_signing_alg_values_supported: ["EdDSA"],
	token_endpoint_auth_methods_supported: ["client_secret_basic"],
	backchannel_logout_supported: true,
	backchannel_logout_session_supported: true,
};

// As the container's first process it gets no default signal handling.
process.on("SIGTERM", () => process.exit(0));

Bun.serve({
	port: Number(PORT),
	async fetch(request) {
		const { pathname, searchParams } = new URL(request.url);
		console.log(request.method, pathname);
		switch (`${request.method} ${pathname}`) {
			case "GET /.well-known/openid-configuration":
				return Response.json(discovery);
			case "GET /keys":
				return Response.json({ keys: [jwk] });
			case "GET /authorize":
				return authorize(searchParams);
			case "POST /token":
				return token(request);
			case "POST /end-session":
				return endSession(searchParams.get("sub"));
			default:
				return new Response("not found", { status: 404 });
		}
	},
});
