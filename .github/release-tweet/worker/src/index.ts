import { OidcError, verifyGithubOidc } from "./oidc.ts";
import { validateTweets } from "./tweetlen.ts";
import { postThread, type PostedTweet, refreshAccessToken, ThreadPostError, whoAmI, XError, type TokenPair, type XClient } from "./xapi.ts";

export interface Env {
  TOKENS: KVNamespace;
  RELEASE_THREADS: DurableObjectNamespace;
  RELEASE_TOKENS: DurableObjectNamespace;
  X_CLIENT_ID: string;
  X_CLIENT_SECRET: string;
  ADMIN_TOKEN: string;
  GITHUB_REPOSITORY: string;
  GITHUB_ENVIRONMENT: string;
  OIDC_AUDIENCE: string;
  /** Live posts are only accepted from this workflow file (path without @ref), e.g. RaoFoundation/subtensor/.github/workflows/watch-mainnet-release.yml */
  LIVE_WORKFLOW: string;
  /** Live posts are only accepted from this git ref, e.g. refs/heads/main */
  LIVE_REF: string;
  X_USERNAME: string;
}

// One Durable Object owns token rotation. KV only seeds/reseeds the initial token.
const KEY_CURRENT = "refresh_token";
const POSTED_TTL_SECONDS = 60 * 60 * 24 * 30;

function json(body: unknown, status = 200): Response {
  return new Response(JSON.stringify(body), { status, headers: { "content-type": "application/json" } });
}

function bearer(request: Request): string | null {
  const h = request.headers.get("authorization") ?? "";
  const m = /^Bearer\s+(\S+)$/i.exec(h);
  return m ? m[1] : null;
}

async function sha256(s: string): Promise<Uint8Array> {
  return new Uint8Array(await crypto.subtle.digest("SHA-256", new TextEncoder().encode(s)));
}

/** Constant-time comparison of two secrets via their hashes. */
async function secretEquals(a: string, b: string): Promise<boolean> {
  const [ha, hb] = await Promise.all([sha256(a), sha256(b)]);
  let diff = 0;
  for (let i = 0; i < ha.length; i++) diff |= ha[i] ^ hb[i];
  return diff === 0;
}

function xClient(env: Env): XClient {
  return { clientId: env.X_CLIENT_ID, clientSecret: env.X_CLIENT_SECRET };
}

class LockedError extends Error {}

interface StoredTokens {
  current: string;
  previous?: string;
  refreshedAt?: string;
  uncertain?: boolean;
}

/** The sole writer of rotating OAuth tokens, shared by live posts, admin checks, and cron. */
export class ReleaseTokens {
  private state: DurableObjectState;
  private env: Env;
  private operation: Promise<Response> | null = null;

  constructor(state: DurableObjectState, env: Env) {
    this.state = state;
    this.env = env;
  }

  async fetch(request?: Request | string): Promise<Response> {
    if (this.operation) return json({ error: "a token refresh is already in progress" }, 409);
    const reset = typeof request === "string" ? false : request?.method === "DELETE";
    const operation = this.refresh(reset);
    this.operation = operation;
    try {
      return await operation;
    } catch (error) {
      return errorResponse(error);
    } finally {
      if (this.operation === operation) this.operation = null;
    }
  }

  private async refresh(reset = false): Promise<Response> {
    if (reset) {
      await this.state.storage.delete("tokens");
      return json({ reset: true });
    }
    const stored = await this.state.storage.get<StoredTokens>("tokens");
    if (stored?.uncertain) {
      return json({ error: "the last refresh had an uncertain outcome; reconcile the X session before retrying" }, 409);
    }
    const current = stored?.current ?? (await this.env.TOKENS.get(KEY_CURRENT));
    if (!current) throw new XError("no refresh token stored in the Durable Object or seed KV", 500);
    // Persist even the KV-seeded first attempt before contacting X.
    const pending = { current, previous: stored?.previous, uncertain: true };
    await this.state.storage.put("tokens", pending);
    const candidates = [current, stored?.previous].filter((token): token is string => typeof token === "string");
    let lastError: unknown = null;
    for (const candidate of new Set(candidates)) {
      let pair: TokenPair;
      try {
        pair = await refreshAccessToken(xClient(this.env), candidate);
      } catch (error) {
        if (!(error instanceof XError) || error.status < 400 || error.status >= 500) {
          throw new XError("token refresh had an uncertain outcome; reconcile and reseed the X session", 502);
        }
        lastError = error;
        continue;
      }
      const next = { current: pair.refreshToken, previous: candidate, refreshedAt: new Date().toISOString() };
      await this.state.storage.put("tokens", next);
      return json(pair);
    }
    // Every candidate was definitively rejected; the durable marker can be cleared safely.
    await this.state.storage.put("tokens", { current, previous: stored?.previous, uncertain: false });
    throw lastError instanceof Error ? lastError : new XError("token refresh failed", 502);
  }
}

export async function refreshAndStore(env: Env): Promise<TokenPair> {
  const stub = env.RELEASE_TOKENS.get(env.RELEASE_TOKENS.idFromName("release-tokens"));
  const response = await stub.fetch("https://release-tokens.internal/");
  const body = (await response.json()) as Partial<TokenPair> & { error?: string };
  if (!response.ok) {
    if (response.status === 409) throw new LockedError(body.error ?? "a token refresh is already in progress");
    throw new XError(body.error ?? "token refresh failed", 502);
  }
  if (!body.accessToken || !body.refreshToken) throw new XError("token refresh returned an unexpected response", 502);
  return body as TokenPair;
}

function errorResponse(e: unknown): Response {
  if (e instanceof LockedError) return json({ error: e.message }, 503);
  if (e instanceof XError) return json({ error: e.message, x_status: e.status }, e.status === 402 ? 402 : 502);
  return json({ error: "internal error" }, 500);
}

interface PostProgress {
  done: boolean;
  posted: PostedTweet[];
  /** Persisted before every X request so an interruption cannot trigger a duplicate post. */
  inFlight?: boolean;
  /** The last post may have reached X before its progress write failed. */
  needsReconciliation?: boolean;
}

interface ThreadState {
  tweets: string[];
  progress: PostProgress;
}

export class ReleaseThread {
  private state: DurableObjectState;
  private env: Env;
  private posting: Promise<Response> | null = null;

  constructor(state: DurableObjectState, env: Env) {
    this.state = state;
    this.env = env;
  }

  /** Explicitly hold the lock across token refresh and X calls; DO handlers may otherwise interleave at awaits. */
  async fetch(request: Request | string, init?: RequestInit): Promise<Response> {
    if (this.posting) return json({ error: "a post is already in progress for this key" }, 409);
    const operation = this.post(request, init);
    this.posting = operation;
    try {
      return await operation;
    } finally {
      if (this.posting === operation) this.posting = null;
    }
  }

  private async post(request: Request | string, init?: RequestInit): Promise<Response> {
    if (typeof request === "string") request = new Request(request, init);
    const { tweets, key } = (await request.json()) as { tweets: string[]; key: string };
    if (request.method === "DELETE") {
      await this.state.storage.delete("thread");
      await this.env.TOKENS.delete(key);
      return json({ reset: true, key });
    }
    const stored = (await this.state.storage.get<ThreadState>("thread")) ?? {
      tweets,
      progress: { done: false, posted: [] },
    };
    if (JSON.stringify(stored.tweets) !== JSON.stringify(tweets)) {
      return json({ error: "stored thread does not match these tweets, reconcile the release before retrying" }, 409);
    }
    const progress = stored.progress;
    if (progress.inFlight || progress.needsReconciliation) {
      return json({ error: "a post outcome is uncertain; reconcile it on X before retrying", posted: progress.posted }, 409);
    }
    if (progress.done) return json({ error: "already posted for this key", posted: progress.posted }, 409);
    if (progress.posted.length >= tweets.length) {
      return json({ error: "stored progress does not match this thread, reconcile the release", posted: progress.posted }, 409);
    }
    await this.state.storage.put("thread", stored);
    const save = async (posted: PostedTweet[], done: boolean) => {
      const next = { tweets, progress: { done, posted } };
      await this.state.storage.put("thread", next);
      try {
        await this.env.TOKENS.put(key, JSON.stringify(next.progress), { expirationTtl: POSTED_TTL_SECONDS });
      } catch (error) {
        // KV rate limits or outages must never invalidate an authoritative DO checkpoint.
        console.error("could not update the release progress mirror:", error instanceof Error ? error.message : "unknown");
      }
      stored.progress = next.progress;
    };
    try {
      const pair = await refreshAndStore(this.env);
      const posted = await postThread(pair.accessToken, tweets, this.env.X_USERNAME, fetch, progress.posted, (p) =>
        save(p, p.length === tweets.length), async (p) => {
          const next = { tweets, progress: { done: false, posted: p, inFlight: true } };
          await this.state.storage.put("thread", next);
          stored.progress = next.progress;
        },
      );
      return json({ posted });
    } catch (e) {
      if (e instanceof ThreadPostError) {
        const uncertain = e.uncertain;
        const next = { tweets, progress: { ...progress, inFlight: false, posted: e.posted, needsReconciliation: uncertain } };
        await this.state.storage.put("thread", next);
        return json({ error: e.message, posted: e.posted, resumable: !uncertain }, e.status === 402 ? 402 : 502);
      }
      return errorResponse(e);
    }
  }
}


/** Live posting is only allowed from one workflow on one ref; dry runs only need a valid token for the repo and environment. */
function liveAllowed(claims: Record<string, unknown>, env: Env): boolean {
  const workflowRef = typeof claims.job_workflow_ref === "string" ? claims.job_workflow_ref : "";
  return (
    env.LIVE_WORKFLOW !== "" &&
    workflowRef === `${env.LIVE_WORKFLOW}@${env.LIVE_REF}` &&
    claims.ref === env.LIVE_REF
  );
}

async function handleThread(request: Request, env: Env): Promise<Response> {
  if (request.method === "DELETE") {
    const token = bearer(request);
    if (!token || !env.ADMIN_TOKEN || !(await secretEquals(token, env.ADMIN_TOKEN))) {
      return json({ error: "unauthorized" }, 401);
    }
    const value = new URL(request.url).searchParams.get("key") ?? "";
    if (!/^posted:v[A-Za-z0-9._-]+$/.test(value) || value.length > 207) {
      return json({ error: "a release key such as v499 is required" }, 400);
    }
    return env.RELEASE_THREADS.get(env.RELEASE_THREADS.idFromName(value)).fetch("https://release-thread.internal/", {
      method: "DELETE",
      headers: { "content-type": "application/json" },
      body: JSON.stringify({ tweets: [], key: value }),
    });
  }
  const token = bearer(request);
  if (!token) return json({ error: "unauthorized" }, 401);
  let claims: Record<string, unknown>;
  try {
    claims = await verifyGithubOidc(token, {
      audience: env.OIDC_AUDIENCE,
      repository: env.GITHUB_REPOSITORY,
      environment: env.GITHUB_ENVIRONMENT,
    });
  } catch (e) {
    return json({ error: "unauthorized", reason: e instanceof OidcError ? e.message : "invalid token" }, 401);
  }

  let body: { tweets?: unknown; dry_run?: unknown; key?: unknown };
  try {
    body = await request.json();
  } catch {
    return json({ error: "body must be JSON" }, 400);
  }
  const check = validateTweets(body.tweets);
  if (!check.ok) return json({ error: check.error }, 400);
  const key = typeof body.key === "string" && body.key.length > 0 && body.key.length <= 200 ? `posted:${body.key}` : null;

  if (body.dry_run === true) return json({ dry_run: true, would_post: check.tweets, count: check.tweets.length, key });

  if (!liveAllowed(claims, env)) {
    return json({ error: "forbidden", reason: "live posting is only allowed from the release workflow on the configured ref" }, 403);
  }

  // A Durable Object serializes this key and owns its strongly consistent progress.
  // KV is only a best-effort, maintainer-visible mirror.
  if (!key) return json({ error: "a key (one per release) is required for live posts" }, 400);
  return env.RELEASE_THREADS.get(env.RELEASE_THREADS.idFromName(key)).fetch("https://release-thread.internal/", {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ tweets: check.tweets, key }),
  });

}

/** Admin-only: refresh the token end to end and make one read-only call. Never posts. */
async function handleAdminCheck(request: Request, env: Env): Promise<Response> {
  const token = bearer(request);
  if (!token || !env.ADMIN_TOKEN || !(await secretEquals(token, env.ADMIN_TOKEN))) return json({ error: "unauthorized" }, 401);
  try {
    const pair = await refreshAndStore(env);
    const me = await whoAmI(pair.accessToken);
    return json({
      refreshed: true,
      stored_in_kv: true,
      expires_in: pair.expiresIn,
      scopes: pair.scope.split(" ").filter(Boolean),
      users_me: me,
    });
  } catch (e) {
    return errorResponse(e);
  }
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    const { pathname } = new URL(request.url);
    if (pathname === "/thread" && ["POST", "DELETE"].includes(request.method)) return handleThread(request, env);
    if (pathname === "/admin/check" && request.method === "POST") return handleAdminCheck(request, env);
    if (pathname === "/admin/reseed" && request.method === "POST") {
      const token = bearer(request);
      if (!token || !env.ADMIN_TOKEN || !(await secretEquals(token, env.ADMIN_TOKEN))) return json({ error: "unauthorized" }, 401);
      if (!(await env.TOKENS.get(KEY_CURRENT))) return json({ error: "put a fresh refresh_token in seed KV first" }, 400);
      return env.RELEASE_TOKENS.get(env.RELEASE_TOKENS.idFromName("release-tokens")).fetch(new Request("https://release-tokens.internal/", { method: "DELETE" }));
    }
    if (pathname === "/healthz" && request.method === "GET") return json({ ok: true });
    return json({ error: "not found" }, 404);
  },

  async scheduled(_event: ScheduledController, env: Env): Promise<void> {
    try {
      await refreshAndStore(env);
      console.log("weekly token refresh ok");
    } catch (e) {
      console.error("weekly token refresh failed:", e instanceof Error ? e.message : "unknown");
      throw e;
    }
  },
};
