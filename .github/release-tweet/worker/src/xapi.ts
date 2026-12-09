// X API helpers: OAuth 2.0 refresh with rotating refresh tokens, and posting.
export const X_TOKEN_URL = "https://api.x.com/2/oauth2/token";
export const X_TWEETS_URL = "https://api.x.com/2/tweets";
export const X_ME_URL = "https://api.x.com/2/users/me";

export interface XClient {
  clientId: string;
  clientSecret: string;
}

export interface TokenPair {
  accessToken: string;
  refreshToken: string;
  expiresIn: number;
  scope: string;
}

export class XError extends Error {
  status: number;
  constructor(message: string, status: number) {
    super(message);
    this.status = status;
  }
}

/** Never includes token values in errors. */
export async function refreshAccessToken(
  client: XClient,
  refreshToken: string,
  fetchFn: typeof fetch = fetch,
): Promise<TokenPair> {
  const body = new URLSearchParams({
    grant_type: "refresh_token",
    refresh_token: refreshToken,
    client_id: client.clientId,
  });
  const res = await fetchFn(X_TOKEN_URL, {
    method: "POST",
    headers: {
      authorization: `Basic ${btoa(`${client.clientId}:${client.clientSecret}`)}`,
      "content-type": "application/x-www-form-urlencoded",
    },
    redirect: "manual",
    body,
  });
  const text = await res.text();
  let json: Record<string, unknown> = {};
  try {
    json = JSON.parse(text);
  } catch {
    // leave empty
  }
  if (!res.ok) {
    const code = typeof json.error === "string" ? json.error : `http_${res.status}`;
    const desc = typeof json.error_description === "string" ? json.error_description : "";
    throw new XError(`token refresh failed: ${code}${desc ? ` (${desc})` : ""}`, res.status);
  }
  if (typeof json.access_token !== "string" || typeof json.refresh_token !== "string") {
    throw new XError("token refresh returned an unexpected response", 502);
  }
  return {
    accessToken: json.access_token,
    refreshToken: json.refresh_token,
    expiresIn: typeof json.expires_in === "number" ? json.expires_in : 0,
    scope: typeof json.scope === "string" ? json.scope : "",
  };
}

export interface PostedTweet {
  id: string;
  url: string;
}

export class ThreadPostError extends Error {
  status: number;
  posted: PostedTweet[];
  uncertain: boolean;
  constructor(message: string, status: number, posted: PostedTweet[], uncertain = false) {
    super(message);
    this.status = status;
    this.posted = posted;
    this.uncertain = uncertain;
  }
}

/** Posts tweets as a reply chain. On failure, throws ThreadPostError carrying what was already posted. */
export async function postThread(
  accessToken: string,
  tweets: string[],
  username: string,
  fetchFn: typeof fetch = fetch,
  alreadyPosted: PostedTweet[] = [],
  onPosted: (posted: PostedTweet[]) => Promise<void> = async () => {},
  onPosting: (posted: PostedTweet[]) => Promise<void> = async () => {},
): Promise<PostedTweet[]> {
  const posted: PostedTweet[] = [...alreadyPosted];
  let previous: string | null = posted.length > 0 ? posted[posted.length - 1].id : null;
  for (const text of tweets.slice(posted.length)) {
    const payload: Record<string, unknown> = { text };
    if (previous) payload.reply = { in_reply_to_tweet_id: previous };
    try {
      await onPosting(posted);
    } catch {
      throw new ThreadPostError(
        `could not record the start of tweet ${posted.length + 1}; no post was attempted`,
        500,
        posted,
      );
    }
    let res: Response;
    let raw: string;
    try {
      res = await fetchFn(X_TWEETS_URL, {
        method: "POST",
        headers: { authorization: `Bearer ${accessToken}`, "content-type": "application/json" },
        redirect: "manual",
        body: JSON.stringify(payload),
      });
      raw = await res.text();
    } catch {
      throw new ThreadPostError(
        `posting tweet ${posted.length + 1} of ${tweets.length} had an uncertain outcome; reconcile it on X before retrying`,
        502,
        posted,
        true,
      );
    }
    let json: { data?: { id?: string }; title?: string; detail?: string } = {};
    try {
      json = JSON.parse(raw);
    } catch {
      // leave empty
    }
    if (!res.ok || !json.data?.id) {
      const why = [json.title, json.detail].filter(Boolean).join(": ") || `http ${res.status}`;
      // A 4xx response establishes rejection; transport, 5xx, or malformed success may still have committed.
      const uncertain = res.status < 400 || res.status >= 500 || (res.ok && !json.data?.id);
      const outcome = uncertain ? "had an uncertain outcome; reconcile it on X before retrying" : `was rejected: ${why}`;
      throw new ThreadPostError(`posting tweet ${posted.length + 1} of ${tweets.length} ${outcome}`, res.status, posted, uncertain);
    }
    previous = json.data.id;
    posted.push({ id: previous, url: `https://x.com/${username}/status/${previous}` });
    try {
      await onPosted(posted);
    } catch (error) {
      throw new ThreadPostError(
        `progress write failed after tweet ${posted.length} was accepted; reconcile it on X before retrying`,
        502,
        posted,
        true,
      );
    }
  }
  return posted;
}

/** Read-only check that the access token works for the user context. Returns the HTTP status and username if any. */
export async function whoAmI(
  accessToken: string,
  fetchFn: typeof fetch = fetch,
): Promise<{ status: number; username?: string; title?: string }> {
  const res = await fetchFn(X_ME_URL, { headers: { authorization: `Bearer ${accessToken}` }, redirect: "manual" });
  let json: { data?: { username?: string }; title?: string } = {};
  try {
    json = await res.json();
  } catch {
    // leave empty
  }
  return { status: res.status, username: json.data?.username, title: json.title };
}
