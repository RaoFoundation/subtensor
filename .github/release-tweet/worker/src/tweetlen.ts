// X counts every URL as 23 characters and some code points as 2 ("weighted" length).
const URL_RE = /https?:\/\/[^\s]+/g;
const URL_WEIGHT = 23;

function weight(cp: number): number {
  if (
    (cp >= 0 && cp <= 4351) ||
    (cp >= 8192 && cp <= 8205) ||
    (cp >= 8208 && cp <= 8223) ||
    (cp >= 8242 && cp <= 8247)
  ) {
    return 1;
  }
  return 2;
}

export function weightedLength(text: string): number {
  let total = 0;
  const stripped = text.replace(URL_RE, () => {
    total += URL_WEIGHT;
    return "";
  });
  for (const ch of stripped.normalize("NFC")) {
    total += weight(ch.codePointAt(0)!);
  }
  return total;
}

export const MAX_TWEET_WEIGHT = 280;
export const MAX_THREAD_TWEETS = 25;

export type ThreadCheck = { ok: true; tweets: string[] } | { ok: false; error: string };

export function validateTweets(input: unknown): ThreadCheck {
  if (!Array.isArray(input) || input.length === 0) {
    return { ok: false, error: "tweets must be a non-empty array of strings" };
  }
  if (input.length > MAX_THREAD_TWEETS) {
    return { ok: false, error: `at most ${MAX_THREAD_TWEETS} tweets per thread` };
  }
  for (let i = 0; i < input.length; i++) {
    const t = input[i];
    if (typeof t !== "string" || t.trim() === "") {
      return { ok: false, error: `tweet ${i + 1} must be a non-empty string` };
    }
    const len = weightedLength(t);
    if (len > MAX_TWEET_WEIGHT) {
      return { ok: false, error: `tweet ${i + 1} is ${len} characters (max ${MAX_TWEET_WEIGHT})` };
    }
  }
  return { ok: true, tweets: input as string[] };
}
