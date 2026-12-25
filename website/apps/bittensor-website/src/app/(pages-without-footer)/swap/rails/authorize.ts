/**
 * A wallet answers 4100 ("not authorized") when the page's connection lapsed while the page
 * still shows the account: the wallet was locked and unlocked, the site was disconnected in
 * the wallet, or the wallet grants accounts per network and the page's network was never
 * granted. The page then asks the wallet once to authorize the account on its network, and
 * sends the request again.
 */

type Request = (args: {method: string; params?: unknown}) => Promise<unknown>;

/** Requests that a wallet answers only for an authorized account. */
const SIGNING = new Set([
  'eth_sendTransaction',
  'personal_sign',
  'eth_sign',
  'eth_signTypedData_v4',
]);

export function isUnauthorized(error: unknown): boolean {
  const e = error as {code?: unknown; message?: string; cause?: unknown} | null;
  if (!e) return false;
  if (e.code === 4100 || e.code === '4100') return true;
  if (/not been authori[sz]ed/i.test(e.message ?? '')) return true;
  return e.cause ? isUnauthorized(e.cause) : false;
}

/** Asks the wallet to authorize an account for this page on `chainId`. */
export async function authorize(request: Request, chainId: number): Promise<void> {
  await request({method: 'wallet_requestPermissions', params: [{eth_accounts: {}}]}).catch(
    async (error) => {
      // A wallet without the permissions call is asked to connect accounts instead.
      if (isUnauthorized(error) || (error as {code?: unknown}).code === 4001) throw error;
      await request({method: 'eth_requestAccounts'});
    },
  );
  const current = Number(await request({method: 'eth_chainId'}));
  if (current !== chainId) {
    await request({
      method: 'wallet_switchEthereumChain',
      params: [{chainId: `0x${chainId.toString(16)}`}],
    });
  }
}

/** `request`, with one authorization and one retry when the wallet answers 4100. */
export function authorizing(request: Request, chainId: number): Request {
  return async (args) => {
    try {
      return await request(args);
    } catch (error) {
      if (!SIGNING.has(args.method) || !isUnauthorized(error)) throw error;
      await authorize(request, chainId);
      return request(args);
    }
  };
}
