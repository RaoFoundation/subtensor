import { test } from "node:test";
import assert from "node:assert/strict";
import { generateKeyPairSync, sign } from "node:crypto";
import worker, { ReleaseThread, ReleaseTokens, type Env } from "../src/index.ts";
import { resetJwksCache } from "../src/oidc.ts";

const { privateKey, publicKey } = generateKeyPairSync("rsa", { modulusLength: 2048 });
const jwk = { ...publicKey.export({ format: "jwk" }), kid: "k1", alg: "RS256", use: "sig" };
const b64 = (o: unknown) => Buffer.from(JSON.stringify(o)).toString("base64url");
const now = Math.floor(Date.now() / 1000);
const LIVE = "RaoFoundation/subtensor/.github/workflows/watch-mainnet-release.yml";

function mint(over: Record<string, unknown> = {}) {
  const h = b64({ alg: "RS256", kid: "k1", typ: "JWT" });
  const p = b64({
    iss: "https://token.actions.githubusercontent.com",
    aud: "bittensor-release-tweet",
    repository: "RaoFoundation/subtensor",
    environment: "release",
    ref: "refs/heads/main",
    job_workflow_ref: `${LIVE}@refs/heads/main`,
    iat: now,
    nbf: now,
    exp: now + 300,
    ...over,
  });
  return `${h}.${p}.${sign("RSA-SHA256", Buffer.from(`${h}.${p}`), privateKey).toString("base64url")}`;
}

function makeEnv(): Env & { store: Map<string, string> } {
  const store = new Map<string, string>([["refresh_token", "rt-0"]]);
  const TOKENS = {
    get: async (k: string) => store.get(k) ?? null,
    put: async (k: string, v: string) => {
      if (k.startsWith("posted:")) throw new Error("KV mirror write rate limited");
      store.set(k, v);
    },
    delete: async (k: string) => void store.delete(k),
  } as unknown as KVNamespace;
  const threads = new Map<string, ReleaseThread>();
  const RELEASE_THREADS = {
    idFromName: (key: string) => key,
    get: (key: string) => {
      if (!threads.has(key)) {
        const values = new Map<string, unknown>();
        const state = {
          storage: {
            get: async (k: string) => values.get(k),
            put: async (k: string, v: unknown) => void values.set(k, v),
            delete: async (k: string) => void values.delete(k),
          },
        } as DurableObjectState;
        threads.set(key, new ReleaseThread(state, env));
      }
      return threads.get(key)!;
    },
  } as unknown as DurableObjectNamespace;
  const env = {
    store,
    TOKENS,
    RELEASE_THREADS,
    RELEASE_TOKENS: null as unknown as DurableObjectNamespace,
    X_CLIENT_ID: "id",
    X_CLIENT_SECRET: "secret",
    ADMIN_TOKEN: "admin",
    GITHUB_REPOSITORY: "RaoFoundation/subtensor",
    GITHUB_ENVIRONMENT: "release",
    OIDC_AUDIENCE: "bittensor-release-tweet",
    LIVE_WORKFLOW: LIVE,
    LIVE_REF: "refs/heads/main",
    X_USERNAME: "bittensor",
  };
  let tokens: ReleaseTokens | undefined;
  const tokenValues = new Map<string, unknown>();
  env.RELEASE_TOKENS = {
    idFromName: () => "shared",
    get: () => {
      tokens ??= new ReleaseTokens({ storage: {
        get: async (k: string) => tokenValues.get(k),
        put: async (k: string, v: unknown) => void tokenValues.set(k, v),
        delete: async (k: string) => void tokenValues.delete(k),
      } } as DurableObjectState, env);
      return tokens;
    },
  } as unknown as DurableObjectNamespace;
  return env;
}

interface Calls {
  posts: string[];
  replies: (string | undefined)[];
  failOnPost: number | null;
}

function installFetch(calls: Calls) {
  let rt = 0;
  let id = 100;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const u = String(url);
    if (u.endsWith("/.well-known/jwks")) return new Response(JSON.stringify({ keys: [jwk] }));
    if (u.endsWith("/oauth2/token")) {
      rt += 1;
      return new Response(JSON.stringify({ access_token: "at", refresh_token: `rt-${rt}`, expires_in: 7200, scope: "tweet.write" }));
    }
    if (u.endsWith("/2/tweets")) {
      const payload = JSON.parse(String(init?.body));
      if (calls.failOnPost !== null && calls.posts.length === calls.failOnPost) {
        calls.failOnPost = null;
        return new Response(JSON.stringify({ title: "Boom" }), { status: 400 });
      }
      calls.posts.push(payload.text);
      calls.replies.push(payload.reply?.in_reply_to_tweet_id);
      id += 1;
      return new Response(JSON.stringify({ data: { id: String(id) } }), { status: 201 });
    }
    throw new Error(`unexpected fetch ${u}`);
  }) as typeof fetch;
}

const post = (env: Env, body: unknown, token: string | null) =>
  worker.fetch(
    new Request("https://w/thread", {
      method: "POST",
      headers: token ? { authorization: `Bearer ${token}` } : {},
      body: JSON.stringify(body),
    }),
    env,
  );

test("no or bad token gets 401 and never refreshes", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  assert.equal((await post(env, { tweets: ["a"] }, null)).status, 401);
  assert.equal((await post(env, { tweets: ["a"] }, "x.y.z")).status, 401);
  assert.equal(env.store.get("refresh_token"), "rt-0");
});

test("dry run works from any workflow in the environment and posts nothing", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const res = await post(env, { tweets: ["a"], dry_run: true }, mint({ job_workflow_ref: "RaoFoundation/subtensor/.github/workflows/other.yml@refs/heads/x", ref: "refs/heads/x" }));
  assert.equal(res.status, 200);
  assert.equal(calls.posts.length, 0);
  assert.equal(env.store.get("refresh_token"), "rt-0");
});

test("live posting is refused from another workflow or ref", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const other = mint({ job_workflow_ref: "RaoFoundation/subtensor/.github/workflows/release-tweet-dry-run.yml@refs/heads/main" });
  assert.equal((await post(env, { tweets: ["a"] }, other)).status, 403);
  const branch = mint({ ref: "refs/heads/evil", job_workflow_ref: `${LIVE}@refs/heads/evil` });
  assert.equal((await post(env, { tweets: ["a"] }, branch)).status, 403);
  assert.equal(calls.posts.length, 0);
  assert.equal(env.store.get("refresh_token"), "rt-0");
});

test("live posts need a key", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  assert.equal((await post(env, { tweets: ["a"] }, mint())).status, 400);
  assert.equal(calls.posts.length, 0);
});

test("live post rotates the token before posting and chains replies", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const res = await post(env, { tweets: ["one", "two", "three"], key: "k" }, mint());
  assert.equal(res.status, 200);
  assert.deepEqual(calls.posts, ["one", "two", "three"]);
  assert.deepEqual(calls.replies, [undefined, "101", "102"]);
  assert.equal(env.store.get("refresh_token"), "rt-0");
  const tokens = env.RELEASE_TOKENS.get(env.RELEASE_TOKENS.idFromName("shared")) as ReleaseTokens;
  const durableTokens = await (tokens as unknown as { state: DurableObjectState }).state.storage.get<{ current: string; previous: string }>("tokens");
  assert.equal(durableTokens?.current, "rt-1");
  assert.equal(durableTokens?.previous, "rt-0");
  const again = await post(env, { tweets: ["one", "two", "three"], key: "k" }, mint());
  assert.equal(again.status, 409);
  assert.equal(calls.posts.length, 3);
});

test("a partial failure resumes instead of repeating tweets", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: 2 };
  installFetch(calls);
  const env = makeEnv();
  const first = await post(env, { tweets: ["one", "two", "three"], key: "k" }, mint());
  assert.equal(first.status, 502);
  assert.deepEqual(calls.posts, ["one", "two"]);
  const retry = await post(env, { tweets: ["one", "two", "three"], key: "k" }, mint());
  assert.equal(retry.status, 200);
  assert.deepEqual(calls.posts, ["one", "two", "three"]);
  assert.equal(calls.replies[2], "102");
});

test("concurrent posts for one key serialize instead of duplicating", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const original = globalThis.fetch;
  let releasePost!: () => void;
  const blocked = new Promise<void>((resolve) => { releasePost = resolve; });
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).endsWith("/2/tweets")) await blocked;
    return original(url, init);
  }) as typeof fetch;
  const body = { tweets: ["one", "two"], key: "k" };
  const pending = [post(env, body, mint()), post(env, body, mint())];
  await new Promise((resolve) => setImmediate(resolve));
  releasePost();
  const responses = await Promise.all(pending);
  assert.deepEqual(responses.map((r) => r.status).sort(), [200, 409]);
  assert.deepEqual(calls.posts, ["one", "two"]);
});

test("KV mirror failures do not strand an accepted post", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const body = { tweets: ["one", "two"], key: "k" };
  assert.equal((await post(env, body, mint())).status, 200);
  assert.equal((await post(env, body, mint())).status, 409);
  assert.deepEqual(calls.posts, ["one", "two"]);
  assert.equal(env.store.has("posted:k"), false);
});

test("an in-flight checkpoint blocks a retry", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const stub = env.RELEASE_THREADS.get("posted:k") as ReleaseThread;
  const state = (stub as unknown as { state: DurableObjectState }).state;
  await state.storage.put("thread", { tweets: ["one"], progress: { done: false, posted: [], inFlight: true } });
  assert.equal((await post(env, { tweets: ["one"], key: "k" }, mint())).status, 409);
  assert.deepEqual(calls.posts, []);
});

test("admin reset clears Durable Object progress and its KV mirror", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const body = { tweets: ["one"], key: "v499" };
  assert.equal((await post(env, body, mint())).status, 200);
  env.store.set("posted:v499", "old");
  const denied = await worker.fetch(new Request("https://w/thread?key=posted:v499", { method: "DELETE", headers: { authorization: "Bearer bad" } }), env);
  assert.equal(denied.status, 401);
  const reset = await worker.fetch(new Request("https://w/thread?key=posted:v499", { method: "DELETE", headers: { authorization: "Bearer admin" } }), env);
  assert.equal(reset.status, 200);
  assert.equal(env.store.has("posted:v499"), false);
  assert.equal((await post(env, body, mint())).status, 200);
  assert.deepEqual(calls.posts, ["one", "one"]);
});

test("an ambiguous server response requires reconciliation before retrying", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const original = globalThis.fetch;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const response = await original(url, init);
    if (String(url).endsWith("/2/tweets")) return new Response(response.body, { status: 500 });
    return response;
  }) as typeof fetch;
  const env = makeEnv();
  const body = { tweets: ["one", "two"], key: "k" };
  assert.equal((await post(env, body, mint())).status, 502);
  assert.equal((await post(env, body, mint())).status, 409);
  assert.deepEqual(calls.posts, ["one"]);
});

test("a lost post response stops for reconciliation instead of retrying", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const original = globalThis.fetch;
  let failed = false;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    const response = await original(url, init);
    if (String(url).endsWith("/2/tweets") && !failed) {
      failed = true;
      throw new Error("connection lost after X accepted the post");
    }
    return response;
  }) as typeof fetch;
  const env = makeEnv();
  const body = { tweets: ["one", "two"], key: "k" };
  assert.equal((await post(env, body, mint())).status, 502);
  assert.equal((await post(env, body, mint())).status, 409);
  assert.deepEqual(calls.posts, ["one"]);
});

test("the last tweet ID and completion are one durable checkpoint", async () => {
  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  assert.equal((await post(env, { tweets: ["one"], key: "k" }, mint())).status, 200);
  const stub = env.RELEASE_THREADS.get("posted:k") as ReleaseThread;
  const state = (stub as unknown as { state: DurableObjectState }).state;
  const stored = await state.storage.get<{ progress: { done: boolean; posted: unknown[] } }>("thread");
  assert.equal(stored?.progress.done, true);
  assert.equal(stored?.progress.posted.length, 1);
});

test("an ambiguous token refresh holds until an admin reseeds", async () => {
  resetJwksCache();
  installFetch({ posts: [], replies: [], failOnPost: null });
  const original = globalThis.fetch;
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).endsWith("/oauth2/token")) throw new Error("response lost after rotation");
    return original(url, init);
  }) as typeof fetch;
  const env = makeEnv();
  const stub = env.RELEASE_TOKENS.get("shared") as ReleaseTokens;
  assert.equal((await stub.fetch()).status, 502);
  assert.equal((await stub.fetch()).status, 409);
  const reseed = await worker.fetch(new Request("https://w/admin/reseed", { method: "POST", headers: { authorization: "Bearer admin" } }), env);
  assert.equal(reseed.status, 200);
  assert.equal((await stub.fetch()).status, 502);
});

test("an OAuth refresh redirect preserves uncertainty and does not follow credentials", async () => {
  resetJwksCache();
  installFetch({ posts: [], replies: [], failOnPost: null });
  const original = globalThis.fetch;
  let refreshRedirect = "";
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).endsWith("/oauth2/token")) {
      refreshRedirect = String(init?.redirect);
      return new Response(JSON.stringify({ error: "invalid_grant" }), { status: 302, headers: { location: "https://example.com/not-x" } });
    }
    return original(url, init);
  }) as typeof fetch;
  const env = makeEnv();
  const stub = env.RELEASE_TOKENS.get("shared") as ReleaseTokens;
  assert.equal((await stub.fetch()).status, 502);
  assert.equal((await stub.fetch()).status, 409);
  assert.equal(refreshRedirect, "manual");
});

test("a tweet-create redirect is uncertain, not a rejection", async () => {
  resetJwksCache();
  installFetch({ posts: [], replies: [], failOnPost: null });
  const original = globalThis.fetch;
  let createRedirect = "";
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).endsWith("/2/tweets")) {
      createRedirect = String(init?.redirect);
      return new Response(null, { status: 302, headers: { location: "https://example.com/not-x" } });
    }
    return original(url, init);
  }) as typeof fetch;
  const env = makeEnv();
  assert.equal((await post(env, { tweets: ["one"], key: "k" }, mint())).status, 502);
  assert.equal((await post(env, { tweets: ["one"], key: "k" }, mint())).status, 409);
  assert.equal(createRedirect, "manual");
});

test("the shared token object serializes refresh across callers", async () => {  resetJwksCache();
  const calls: Calls = { posts: [], replies: [], failOnPost: null };
  installFetch(calls);
  const env = makeEnv();
  const original = globalThis.fetch;
  let releaseRefresh!: () => void;
  let refreshStarted!: () => void;
  const blocked = new Promise<void>((resolve) => { releaseRefresh = resolve; });
  const started = new Promise<void>((resolve) => { refreshStarted = resolve; });
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).endsWith("/oauth2/token")) {
      refreshStarted();
      await blocked;
    }
    return original(url, init);
  }) as typeof fetch;
  const stub = env.RELEASE_TOKENS.get("shared") as ReleaseTokens;
  const pending = Promise.all([stub.fetch(), stub.fetch()]);
  await started;
  releaseRefresh();
  const responses = await pending;
  assert.deepEqual(responses.map((response) => response.status).sort(), [200, 409]);
});

test("admin account verification does not follow credential-bearing redirects", async () => {
  resetJwksCache();
  installFetch({ posts: [], replies: [], failOnPost: null });
  const original = globalThis.fetch;
  let accountRedirect = "";
  globalThis.fetch = (async (url: string | URL | Request, init?: RequestInit) => {
    if (String(url).endsWith("/2/users/me")) {
      accountRedirect = String(init?.redirect);
      return new Response(null, { status: 302, headers: { location: "https://example.com/not-x" } });
    }
    return original(url, init);
  }) as typeof fetch;
  const env = makeEnv();
  const response = await worker.fetch(new Request("https://w/admin/check", { method: "POST", headers: { authorization: "Bearer admin" } }), env);
  assert.equal(response.status, 200);
  assert.equal((await response.json() as { users_me: { status: number } }).users_me.status, 302);
  assert.equal(accountRedirect, "manual");
});

test("admin check needs the admin token", async () => {
  installFetch({ posts: [], replies: [], failOnPost: null });
  const env = makeEnv();
  const bad = await worker.fetch(new Request("https://w/admin/check", { method: "POST", headers: { authorization: "Bearer nope" } }), env);
  assert.equal(bad.status, 401);
});
