// Verifies a GitHub Actions OIDC token (RS256) against GitHub's JWKS.
export const GITHUB_ISSUER = "https://token.actions.githubusercontent.com";
export const GITHUB_JWKS_URL = `${GITHUB_ISSUER}/.well-known/jwks`;

export interface OidcPolicy {
  audience: string;
  repository: string;
  environment: string;
}

export type FetchFn = (url: string) => Promise<Response>;

interface Jwk {
  kid: string;
  kty: string;
  n: string;
  e: string;
  alg?: string;
}

const CLOCK_SKEW_SECONDS = 60;
const JWKS_TTL_MS = 10 * 60 * 1000;
const UNKNOWN_KID_REFRESH_COOLDOWN_MS = 60 * 1000;
let jwksCache: { fetchedAt: number; keys: Jwk[] } | null = null;
let jwksRefresh: Promise<Jwk[]> | null = null;
let lastUnknownKidRefreshAt = -Infinity;

export function resetJwksCache(): void {
  jwksCache = null;
  jwksRefresh = null;
  lastUnknownKidRefreshAt = -Infinity;
}

function b64urlToBytes(s: string): Uint8Array {
  const pad = "=".repeat((4 - (s.length % 4)) % 4);
  const bin = atob(s.replace(/-/g, "+").replace(/_/g, "/") + pad);
  const out = new Uint8Array(bin.length);
  for (let i = 0; i < bin.length; i++) out[i] = bin.charCodeAt(i);
  return out;
}

function parseJson(bytes: Uint8Array): Record<string, unknown> {
  const v = JSON.parse(new TextDecoder().decode(bytes));
  if (typeof v !== "object" || v === null || Array.isArray(v)) throw new Error("not an object");
  return v as Record<string, unknown>;
}

async function getKeys(fetchFn: FetchFn, forceRefresh: boolean): Promise<Jwk[]> {
  const now = Date.now();
  if (!forceRefresh && jwksCache && now - jwksCache.fetchedAt < JWKS_TTL_MS) return jwksCache.keys;
  if (forceRefresh && now - lastUnknownKidRefreshAt < UNKNOWN_KID_REFRESH_COOLDOWN_MS) {
    if (jwksCache) return jwksCache.keys;
    throw new Error("unknown-key refresh is cooling down");
  }
  if (jwksRefresh) return jwksRefresh;
  if (forceRefresh) lastUnknownKidRefreshAt = now;
  const operation = (async () => {
    const res = await fetchFn(GITHUB_JWKS_URL);
    if (!res.ok) throw new Error(`jwks fetch failed: ${res.status}`);
    const body = (await res.json()) as { keys?: Jwk[] };
    if (!Array.isArray(body.keys)) throw new Error("jwks malformed");
    jwksCache = { fetchedAt: Date.now(), keys: body.keys };
    return body.keys;
  })();
  jwksRefresh = operation;
  try {
    return await operation;
  } finally {
    if (jwksRefresh === operation) jwksRefresh = null;
  }
}

export class OidcError extends Error {}

/** Returns the verified claims, or throws OidcError. */
export async function verifyGithubOidc(
  token: string,
  policy: OidcPolicy,
  fetchFn: FetchFn = fetch,
  nowSeconds: number = Math.floor(Date.now() / 1000),
): Promise<Record<string, unknown>> {
  const parts = token.split(".");
  if (parts.length !== 3) throw new OidcError("malformed token");
  let header: Record<string, unknown>;
  let claims: Record<string, unknown>;
  try {
    header = parseJson(b64urlToBytes(parts[0]));
    claims = parseJson(b64urlToBytes(parts[1]));
  } catch {
    throw new OidcError("malformed token");
  }
  if (header.alg !== "RS256" || typeof header.kid !== "string") throw new OidcError("unsupported alg");

  let keys: Jwk[];
  try {
    keys = await getKeys(fetchFn, false);
    if (!keys.some((k) => k.kid === header.kid)) keys = await getKeys(fetchFn, true);
  } catch {
    throw new OidcError("could not load signing keys");
  }
  const jwk = keys.find((k) => k.kid === header.kid && k.kty === "RSA");
  if (!jwk) throw new OidcError("unknown signing key");

  const key = await crypto.subtle.importKey(
    "jwk",
    { kty: "RSA", n: jwk.n, e: jwk.e, alg: "RS256", ext: true },
    { name: "RSASSA-PKCS1-v1_5", hash: "SHA-256" },
    false,
    ["verify"],
  );
  const valid = await crypto.subtle.verify(
    "RSASSA-PKCS1-v1_5",
    key,
    b64urlToBytes(parts[2]),
    new TextEncoder().encode(`${parts[0]}.${parts[1]}`),
  );
  if (!valid) throw new OidcError("bad signature");

  if (claims.iss !== GITHUB_ISSUER) throw new OidcError("bad issuer");
  const aud = claims.aud;
  const audOk = typeof aud === "string" ? aud === policy.audience : Array.isArray(aud) && aud.includes(policy.audience);
  if (!audOk) throw new OidcError("bad audience");
  if (typeof claims.exp !== "number" || claims.exp + CLOCK_SKEW_SECONDS < nowSeconds) throw new OidcError("expired");
  if (typeof claims.nbf === "number" && claims.nbf - CLOCK_SKEW_SECONDS > nowSeconds) throw new OidcError("not yet valid");
  if (typeof claims.iat === "number" && claims.iat - CLOCK_SKEW_SECONDS > nowSeconds) throw new OidcError("not yet valid");
  if (claims.repository !== policy.repository) throw new OidcError("wrong repository");
  if (claims.environment !== policy.environment) throw new OidcError("wrong environment");
  return claims;
}
