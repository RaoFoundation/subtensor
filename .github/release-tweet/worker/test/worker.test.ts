import { test } from "node:test";
import assert from "node:assert/strict";
import { generateKeyPairSync, sign } from "node:crypto";
import { resetJwksCache, verifyGithubOidc, type OidcPolicy } from "../src/oidc.ts";
import { validateTweets, weightedLength } from "../src/tweetlen.ts";

const policy: OidcPolicy = { audience: "bittensor-release-tweet", repository: "RaoFoundation/subtensor", environment: "release" };
const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const jwk = { ...publicKey.export({ format: "jwk" }), kid: "k1", alg: "RS256", use: "sig" };
const b64 = (o: unknown) => Buffer.from(typeof o === "string" ? o : JSON.stringify(o)).toString("base64url");
const now = Math.floor(Date.now() / 1000);
const fetchJwks = async () => new Response(JSON.stringify({ keys: [jwk] }));

function mint(over: Record<string, unknown> = {}, kid = "k1") {
  const header = b64({ alg: "RS256", kid, typ: "JWT" });
  const payload = b64({
    iss: "https://token.actions.githubusercontent.com",
    aud: "bittensor-release-tweet",
    repository: "RaoFoundation/subtensor",
    environment: "release",
    iat: now,
    nbf: now,
    exp: now + 300,
    ...over,
  });
  const sig = sign("RSA-SHA256", Buffer.from(`${header}.${payload}`), privateKey).toString("base64url");
  return `${header}.${payload}.${sig}`;
}

test("accepts a valid token", async () => {
  resetJwksCache();
  const claims = await verifyGithubOidc(mint(), policy, fetchJwks, now);
  assert.equal(claims.repository, "RaoFoundation/subtensor");
});

for (const [name, over] of [
  ["wrong audience", { aud: "other" }],
  ["wrong issuer", { iss: "https://evil.example" }],
  ["wrong repository", { repository: "evil/subtensor" }],
  ["wrong environment", { environment: "staging" }],
  ["missing environment", { environment: undefined }],
  ["expired", { exp: now - 3600 }],
  ["not yet valid", { nbf: now + 3600 }],
] as const) {
  test(`rejects ${name}`, async () => {
    resetJwksCache();
    await assert.rejects(verifyGithubOidc(mint(over), policy, fetchJwks, now));
  });
}

test("rejects a bad signature, unknown kid, alg none and garbage", async () => {
  resetJwksCache();
  const good = mint();
  const [h, p] = good.split(".");
  await assert.rejects(verifyGithubOidc(`${h}.${p}.${b64("nope")}`, policy, fetchJwks, now));
  await assert.rejects(verifyGithubOidc(mint({}, "other"), policy, fetchJwks, now));
  await assert.rejects(verifyGithubOidc(`${b64({ alg: "none", kid: "k1" })}.${p}.`, policy, fetchJwks, now));
  await assert.rejects(verifyGithubOidc("not-a-jwt", policy, fetchJwks, now));
});

test("unknown-key JWKS refreshes are coalesced and cooled down", async () => {
  resetJwksCache();
  let calls = 0;
  let release!: () => void;
  const blocked = new Promise<void>((resolve) => { release = resolve; });
  const fetching = async () => {
    calls += 1;
    if (calls === 1) return new Response(JSON.stringify({ keys: [jwk] }));
    await blocked;
    return new Response(JSON.stringify({ keys: [jwk] }));
  };
  await verifyGithubOidc(mint(), policy, fetching, now);
  const pending = Promise.allSettled([
    verifyGithubOidc(mint({}, "unknown"), policy, fetching, now),
    verifyGithubOidc(mint({}, "other"), policy, fetching, now),
  ]);
  await new Promise((resolve) => setImmediate(resolve));
  release();
  await pending;
  await assert.rejects(verifyGithubOidc(mint({}, "unknown"), policy, fetching, now));
  assert.equal(calls, 2);
});

test("tweet length uses X weighting", () => {
  assert.equal(weightedLength("hello"), 5);
  assert.equal(weightedLength("see https://example.com/a/very/long/path?x=1 ok"), 4 + 23 + 3);
  assert.equal(weightedLength("🚀"), 2);
  assert.equal(validateTweets(["a".repeat(280)]).ok, true);
  assert.equal(validateTweets(["a".repeat(281)]).ok, false);
  assert.equal(validateTweets([]).ok, false);
  assert.equal(validateTweets(["ok", ""]).ok, false);
  assert.equal(validateTweets("x").ok, false);
});
