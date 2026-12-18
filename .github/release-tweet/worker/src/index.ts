import { OidcError, verifyGithubOidc } from "./oidc.ts";
import { validateTweets } from "./tweetlen.ts";
import { postThread, type PostedTweet, refreshAccessToken, ThreadPostError, whoAmI, XError, type TokenPair, type XClient } from "./xapi.ts";

export interface Env {
  TOKENS: KVNamespace;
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

// KV layout. The refresh token rotates on every use, so we always write the new one before doing anything else.
const KEY_CURRENT = "refresh_token";
const KEY_PREVIOUS = "refresh_token_prev";
const KEY_REFRESHED_AT = "refreshed_at";
const KEY_LOCK = "refresh_lock";
const LOCK_TTL_SECONDS = 60; // KV minimum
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

/**
 * Refreshes the access token and stores the rotated refresh token in KV before returning.
 * Tries the current token, then the previous one, then re-reads the current one (another refresh may have won the race).
 */
export async function refreshAndStore(env: Env): Promise<TokenPair> {
  if (await env.TOKENS.get(KEY_LOCK)) throw new LockedError("a token refresh is already in progress, retry shortly");
  await env.TOKENS.put(KEY_LOCK, "1", { expirationTtl: LOCK_TTL_SECONDS });
  try {
    const first = await env.TOKENS.get(KEY_CURRENT);
    if (!first) throw new XError("no refresh token stored in KV", 500);
    const tried = new Set<string>();
    const candidates: (() => Promise<string | null>)[] = [
      async () => first,
      () => env.TOKENS.get(KEY_PREVIOUS),
      () => env.TOKENS.get(KEY_CURRENT),
    ];
    let lastError: unknown = null;
    for (const next of candidates) {
      const candidate = await next();
      if (!candidate || tried.has(candidate)) continue;
      tried.add(candidate);
      let pair: TokenPair;
      try {
        pair = await refreshAccessToken(xClient(env), candidate);
      } catch (e) {
        lastError = e;
        continue;
      }
      // Persist the rotated token first; the old one is dead as soon as X answered.
      let stored = false;
      for (let attempt = 0; attempt < 4 && !stored; attempt++) {
        try {
          await env.TOKENS.put(KEY_PREVIOUS, candidate);
          await env.TOKENS.put(KEY_CURRENT, pair.refreshToken);
          await env.TOKENS.put(KEY_REFRESHED_AT, new Date().toISOString());
          stored = true;
        } catch (e) {
          lastError = e;
        }
      }
      if (!stored) throw new XError("refreshed but could not store the new refresh token in KV", 500);
      return pair;
    }
    throw lastError instanceof Error ? lastError : new XError("token refresh failed", 502);
  } finally {
    await env.TOKENS.delete(KEY_LOCK);
  }
}

function errorResponse(e: unknown): Response {
  if (e instanceof LockedError) return json({ error: e.message }, 503);
  if (e instanceof XError) return json({ error: e.message, x_status: e.status }, e.status === 402 ? 402 : 502);
  return json({ error: "internal error" }, 500);
}

interface PostProgress {
  done: boolean;
  posted: PostedTweet[];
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

  // Progress is stored per key (one key per release) so a retry never repeats tweets: a finished key is refused, a partial one resumes.
  // KV is eventually consistent and has no compare-and-set, so two simultaneous requests with one key are not excluded here;
  // the release environment's required reviewers and a single workflow run are what keep that from happening.
  if (!key) return json({ error: "a key (one per release) is required for live posts" }, 400);
  let progress: PostProgress = { done: false, posted: [] };
  const stored = await env.TOKENS.get(key);
  if (stored) {
    progress = JSON.parse(stored) as PostProgress;
    if (progress.done) return json({ error: "already posted for this key", posted: progress.posted }, 409);
    if (progress.posted.length >= check.tweets.length) {
      return json({ error: "stored progress does not match this thread, use a new key", posted: progress.posted }, 409);
    }
  }
  try {
    const pair = await refreshAndStore(env);
    const save = async (posted: PostedTweet[], done: boolean) => {
      await env.TOKENS.put(key, JSON.stringify({ done, posted }), { expirationTtl: POSTED_TTL_SECONDS });
    };
    const posted = await postThread(pair.accessToken, check.tweets, env.X_USERNAME, fetch, progress.posted, (p) =>
      save(p, false),
    );
    await save(posted, true);
    return json({ posted });
  } catch (e) {
    if (e instanceof ThreadPostError) {
      return json({ error: e.message, posted: e.posted, resumable: true }, e.status === 402 ? 402 : 502);
    }
    return errorResponse(e);
  }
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
    if (pathname === "/thread" && request.method === "POST") return handleThread(request, env);
    if (pathname === "/admin/check" && request.method === "POST") return handleAdminCheck(request, env);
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
