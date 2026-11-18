// Who is calling. An auth mode is an object with `authenticate(req, audience)` that answers the
// caller's claims or null. Two exist: `token` (an HS256 bearer token; in the standalone the app
// signs it with the secret it passes in STANDALONE_JWT_SECRET) and `none` (loopback only, see
// config.js). A remote deployment that logs users in some other way adds a mode here.
//
// The token rides only in `Authorization: Bearer`; no cookie is read, so a cross-site request
// carries no credential (security review §4.5).
import crypto from "node:crypto";

const b64 = (value) => Buffer.from(JSON.stringify(value)).toString("base64url");
const mac = (body, secret) => crypto.createHmac("sha256", secret).update(body).digest("base64url");

export function signHs256(claims, secret) {
  const body = `${b64({ alg: "HS256", typ: "JWT" })}.${b64(claims)}`;
  return `${body}.${mac(body, secret)}`;
}

// The claims of a valid token for `audience`, or null.
export function verifyHs256(token, secret, audience, now = Date.now() / 1000) {
  const parts = token.split(".");
  if (parts.length !== 3) return null;
  const [head, payload, signature] = parts;
  const expected = Buffer.from(mac(`${head}.${payload}`, secret));
  const given = Buffer.from(signature);
  if (given.length !== expected.length || !crypto.timingSafeEqual(given, expected)) return null;
  let header, claims;
  try {
    header = JSON.parse(Buffer.from(head, "base64url").toString("utf8"));
    claims = JSON.parse(Buffer.from(payload, "base64url").toString("utf8"));
  } catch {
    return null;
  }
  // The algorithm is fixed, whatever the header asks for.
  if (header?.alg !== "HS256" || header.crit !== undefined) return null;
  if (typeof claims?.sub !== "string" || typeof claims.exp !== "number" || claims.exp <= now) return null;
  if (claims.nbf !== undefined && !(typeof claims.nbf === "number" && claims.nbf <= now)) return null;
  // `web` for the pages' REST calls, `mcp` for /api/mcp. Checked when present; the app does not
  // put one in yet, so a token without `aud` passes for both until it does (security review §4.5).
  if (claims.aud !== undefined && ![claims.aud].flat().includes(audience)) return null;
  return claims;
}

export function createAuth({ authMode, secret }) {
  if (authMode === "none") return { mode: "none", authenticate: () => ({ sub: "local" }) };
  return {
    mode: "token",
    authenticate(req, audience) {
      const match = /^Bearer ([A-Za-z0-9_.-]+)$/.exec(req.headers.authorization || "");
      return match ? verifyHs256(match[1], secret, audience) : null;
    },
  };
}
