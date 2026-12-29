/**
 * Everything the page reads from, and writes to, the two chains. Reads go through public
 * RPC endpoints; writes go through the wallet.
 */

import {Contract, Interface, JsonRpcProvider, type Signer} from 'ethers';
import {stablesOf, type RailsConfig, type Service, type Stablecoin} from '../config';
import {
  ERC20_ABI,
  DRIP_ABI,
  FAUCET_ABI,
  INDEX_TOKEN_ABI,
  MULTICALL_ABI,
  MULTICALL_ADDRESS,
  PORTAL_ABI,
  TOKEN_ABI,
  VAULT_ABI,
} from './abi';
import {gammaSpentKey, littleEndian, tusdBalanceKey} from './accounts';
import {openHub, type Hub} from './hub';
import {
  alphaRate,
  baskets as hubBaskets,
  betaAllowed,
  gammaServices,
  markets,
  quoteOrder,
  receipt,
  subnetSpot,
  taoVault,
  type HubBasket,
} from './hubApi';

export {betaAllowed, subnetSpot};
import {destinationOf, type Source, type Target} from './orders';
import {RATE_SCALE, STABLE_SCALE, ZERO} from './units';

/** A canonical token on the spoke. */
export type Token = {
  kind: 'tao' | 'alpha' | 'basket';
  /** The market id of an alpha token, the id of a basket's token, 0 for TAO. */
  netuid: number;
  /** The netuid of an alpha token's subnet: its market id, unless the netuid was registered again. */
  subnet?: number;
  address: string;
  symbol: string;
  name: string;
  /** An alpha token whose market takes sales only: its pool is thin, or it is blocked. */
  salesOnly?: boolean;
  /** An alpha token whose subnet was dissolved: its holders can still sell it. */
  closed?: boolean;
  /** A basket's token: the basket as the hub has it, with its validators' names. */
  basket?: HubBasket;
};

/** What an account holds of a token. */
export type Holding = {
  balance: bigint;
  /**
   * For an alpha token: the alpha the tokens are worth now. For a basket's token: the
   * TAO they are worth.
   */
  worth: bigint | null;
  /** What they were worth, in the same unit, when the account got them. */
  principal: bigint | null;
};

export type Quote = {ok: true; amountOut: bigint} | {ok: false; reason: string};

/** What the hub did with an order. */
export type OrderStatus = 'pending' | 'settled' | 'refunded' | 'rejected' | 'skipped';

/** Spoke asset kinds from `Wire.sol` — stable is the only credit that can leave USDC owed. */
export const ASSET_STABLE = 0;

/** The portal carried out the hub's answer to an order. */
export type Answer = {
  amount: bigint;
  refund: boolean;
  hash: string;
  /** Recipient named in the Credited event. */
  to: string;
  /** Wire asset kind (0 = USDC, others mint tokens directly). */
  asset: number;
  /** An AML oracle lists the recipient: the portal froze the credit and paid nothing. */
  frozen: boolean;
  /**
   * What of this payment the vault did not pay at once (`PaymentDeferred` in the same
   * transaction), in the stablecoin's 6 decimals. Zero: it was paid in full.
   */
  deferred: bigint;
};

export type Rails = {
  config: RailsConfig;
  spoke: JsonRpcProvider;
  hub: Hub;
  portal: Contract;
  stable: Contract;
};

const PORTAL = new Interface(PORTAL_ABI);

const STATUSES: OrderStatus[] = ['pending', 'settled', 'refunded', 'rejected', 'skipped'];

export function openRails(config: RailsConfig): Rails | null {
  if (!config.contracts) return null;
  const spoke = new JsonRpcProvider(config.spoke.rpcUrl, config.spoke.chainId, {
    staticNetwork: true,
  });
  const hub = openHub(config.hub.rpcUrl);
  return {
    config,
    spoke,
    hub,
    portal: new Contract(config.contracts.portal, PORTAL_ABI, spoke),
    stable: new Contract(config.contracts.stable, ERC20_ABI, spoke),
  };
}

const ERC20 = new Interface(ERC20_ABI);
const INDEX = new Interface(INDEX_TOKEN_ABI);

/**
 * Many reads of the spoke in one call (Multicall3): a public endpoint counts requests, and
 * the page reads every token. A read that fails gives `null`.
 */
async function multicall(
  rails: Rails,
  calls: {target: string; data: string}[],
): Promise<(string | null)[]> {
  const multicall = new Contract(MULTICALL_ADDRESS, MULTICALL_ABI, rails.spoke);
  const results: (string | null)[] = [];
  for (let at = 0; at < calls.length; at += 200) {
    const chunk = calls.slice(at, at + 200);
    const answers = (await multicall.aggregate3(
      chunk.map((call) => ({target: call.target, allowFailure: true, callData: call.data})),
    )) as {success: boolean; returnData: string}[];
    results.push(...answers.map((answer) => (answer.success ? answer.returnData : null)));
  }
  return results;
}

/** What the page keeps of the tokens between loads: what never changes. */
type TokenCache = {
  at: number;
  tokens: Token[];
  tao: Token | null;
  label: {name: string; symbol: string} | null;
  /** The address of each alpha token that exists, by netuid. */
  alphas: Map<number, string>;
};
const tokenCaches = new WeakMap<Rails, TokenCache>();
/** How often the page asks for the list of tokens again. */
const TOKENS_TTL_MS = 60_000;

/**
 * Canonical TAO first, then the alpha token of every market that the hub lists on this
 * bridge and the portal has created, then the token of every basket that the hub has
 * listed on this bridge. The `markets` setting, if it names any, keeps only those
 * subnets, in its order.
 *
 * The names of alpha tokens are the hub's registry (which the hub keeps with the names
 * that subnets publish) after the portal's label: the same as the tokens' own `name()`.
 */
export async function loadTokens(rails: Rails): Promise<Token[]> {
  const cache = tokenCaches.get(rails) ?? {
    at: 0,
    tokens: [],
    tao: null,
    label: null,
    alphas: new Map<number, string>(),
  };
  tokenCaches.set(rails, cache);
  if (cache.tokens.length > 0 && Date.now() - cache.at < TOKENS_TTL_MS) return cache.tokens;

  if (!cache.tao) {
    const address: string = await rails.portal.tao();
    const token = new Contract(address, ERC20_ABI, rails.spoke);
    const [symbol, name] = await Promise.all([token.symbol(), token.name()]);
    cache.tao = {kind: 'tao', netuid: 0, address, symbol, name};
  }
  if (!cache.label) {
    const [name, symbol] = (await rails.portal.label()) as [string, string];
    cache.label = {name, symbol};
  }
  const listed = await markets(rails.hub, rails.config.hub.bridge).catch(() => []);
  const wanted = rails.config.markets;
  const chosen = (
    wanted.length > 0
      ? wanted.flatMap((netuid) => listed.filter((market) => market.netuid === netuid))
      : [...listed].sort((a, b) => a.netuid - b.netuid)
  );
  // Which tokens the portal has created since the last load.
  const unknown = chosen.filter((market) => !cache.alphas.has(market.netuid));
  const portal = await rails.portal.getAddress();
  const created = await multicall(
    rails,
    unknown.map((market) => ({
      target: portal,
      data: PORTAL.encodeFunctionData('alphaTokens', [market.netuid]),
    })),
  );
  unknown.forEach((market, i) => {
    const data = created[i];
    if (!data) return;
    const address = String(PORTAL.decodeFunctionResult('alphaTokens', data)[0]);
    if (!/^0x0+$/.test(address)) cache.alphas.set(market.netuid, address);
  });
  const label = cache.label;
  const alphas: Token[] = chosen.flatMap((market) => {
    const address = cache.alphas.get(market.netuid);
    if (!address) return [];
    return [
      {
        kind: 'alpha' as const,
        netuid: market.netuid,
        subnet: market.subnet,
        address,
        name: label.name + market.name,
        // Alpha is always staked: the symbol is the subnet's own, with no prefix.
        symbol: market.symbol,
        salesOnly: market.status !== 'open',
        closed: market.status === 'windingDown',
      },
    ];
  });
  // The baskets are the hub's: each that has a token on this bridge, with its validators.
  const fromHub = await hubBaskets(rails.hub, rails.config.hub.bridge).catch(() => []);
  const baskets: Token[] = fromHub.flatMap((basket) =>
    basket.token
      ? [
          {
            kind: 'basket' as const,
            netuid: basket.basket,
            address: basket.token,
            name: label.name + basket.name,
            symbol: basket.symbol,
            salesOnly: basket.status !== 'open',
            basket,
          },
        ]
      : [],
  );
  cache.tokens = [cache.tao, ...alphas, ...baskets];
  cache.at = Date.now();
  return cache.tokens;
}

const serviceCaches = new WeakMap<Rails, {at: number; services: Service[]}>();

/**
 * The services that sell credits, as the hub has them now: every service of a subnet where
 * gamma can be minted. A service is named by its subnet's alpha symbol on this bridge, or
 * `SN<netuid>` without a market. The `services` setting, if it names any, keeps only those
 * accounts, with its own names, in its order.
 */
export async function loadServices(rails: Rails): Promise<Service[]> {
  const cache = serviceCaches.get(rails);
  if (cache && Date.now() - cache.at < TOKENS_TTL_MS) return cache.services;
  const [found, listed] = await Promise.all([
    gammaServices(rails.hub),
    markets(rails.hub, rails.config.hub.bridge).catch(() => []),
  ]);
  // Services are of the subnet that lives at a netuid now: a dissolved one's market is not.
  const symbols = new Map(
    listed
      .filter((market) => market.status !== 'windingDown')
      .map((market) => [market.subnet, market.symbol]),
  );
  const fromHub: Service[] = found.map((service) => ({
    netuid: service.netuid,
    name: symbols.get(service.netuid) ?? `SN${service.netuid}`,
    account: service.account,
  }));
  const wanted = rails.config.services;
  const services =
    wanted.length > 0
      ? wanted.flatMap((w) =>
          fromHub.some((s) => s.account.toLowerCase() === w.account.toLowerCase()) ? [w] : [],
        )
      : fromHub;
  serviceCaches.set(rails, {at: Date.now(), services});
  return services;
}

/**
 * What `account` holds of each token, in two calls to the spoke: the balances, then the
 * principal and the reported rate of the alpha and basket tokens that it holds.
 */
export async function loadHoldings(
  rails: Rails,
  tokens: Token[],
  account: string,
): Promise<Record<string, Holding>> {
  const balances = await multicall(
    rails,
    tokens.map((token) => ({
      target: token.address,
      data: ERC20.encodeFunctionData('balanceOf', [account]),
    })),
  );
  const holdings: Record<string, Holding> = {};
  const held: Token[] = [];
  tokens.forEach((token, i) => {
    // A token that the hub listed and the portal has not created yet has no code: the
    // call returns nothing.
    const data = balances[i];
    const balance =
      data && data !== '0x' ? (ERC20.decodeFunctionResult('balanceOf', data)[0] as bigint) : ZERO;
    holdings[token.address] = {balance, worth: null, principal: null};
    if (balance > ZERO) held.push(token);
  });
  const details = await multicall(
    rails,
    held.flatMap((token) => [
      {target: token.address, data: INDEX.encodeFunctionData('principalOf', [account])},
      {target: token.address, data: INDEX.encodeFunctionData('rate')},
    ]),
  );
  await Promise.all(
    held.map(async (token, i) => {
      const principalData = details[2 * i];
      const rateData = details[2 * i + 1];
      const principal = principalData
        ? (INDEX.decodeFunctionResult('principalOf', principalData)[0] as bigint)
        : null;
      const reported = rateData ? (INDEX.decodeFunctionResult('rate', rateData)[0] as bigint) : ZERO;
      // The live rate is on Bittensor. The token's own is what the hub last reported.
      const live = await liveRate(rails, token).catch(() => ZERO);
      const rate = live > ZERO ? live : reported;
      const balance = holdings[token.address].balance;
      holdings[token.address] = {
        balance,
        worth: rate > ZERO ? (balance * rate) / RATE_SCALE : null,
        principal,
      };
    }),
  );
  return holdings;
}

/** What one share of `token` is worth now on Bittensor, times 1e18; zero if unknown. */
async function liveRate(rails: Rails, token: Token): Promise<bigint> {
  switch (token.kind) {
    case 'alpha':
      return alphaRate(rails.hub, token.netuid);
    case 'tao':
      return (await taoVault(rails.hub)).rate;
    case 'basket':
      return token.basket?.rate ?? ZERO;
  }
}

/**
 * The page counts every stablecoin as dollars with 6 decimals: the vault takes USDC and
 * USDS one for one. A coin with more decimals is scaled at the wallet.
 */
const coinScale = (coin: Stablecoin) => BigInt(10) ** BigInt(Math.max(0, coin.decimals - 6));

/** The default stablecoin of the deployment. */
export const defaultCoin = (rails: Rails): Stablecoin => stablesOf(rails.config)[0];

/** What `account` holds of `coin`, as dollars with 6 decimals, rounded down. */
export async function stableBalance(
  rails: Rails,
  account: string,
  coin: Stablecoin = defaultCoin(rails),
): Promise<bigint> {
  const balance: bigint = await new Contract(coin.address, ERC20_ABI, rails.spoke).balanceOf(
    account,
  );
  return balance / coinScale(coin);
}

/** The stablecoin that the vault pays `account` in. */
export async function payoutOf(rails: Rails, account: string): Promise<string> {
  const vault = new Contract(rails.config.contracts!.vault, VAULT_ABI, rails.spoke);
  return String(await vault.payoutOf(account));
}

/** Has the vault pay the signer in `coin` from now on. */
export async function setPayout(rails: Rails, signer: Signer, coin: Stablecoin): Promise<void> {
  const vault = new Contract(rails.config.contracts!.vault, VAULT_ABI, signer);
  await (await vault.setPayoutToken(coin.address)).wait();
}

export async function loadHolding(rails: Rails, token: Token, account: string): Promise<Holding> {
  const contract = new Contract(token.address, INDEX_TOKEN_ABI, rails.spoke);
  const [balance, principal, reported, live] = await Promise.all([
    // Nothing is held of a token that the portal has not created yet.
    (contract.balanceOf(account) as Promise<bigint>).catch(() => ZERO),
    (contract.principalOf(account) as Promise<bigint>).catch(() => null),
    (contract.rate() as Promise<bigint>).catch(() => ZERO),
    // The live rate is on Bittensor. The token's own is what the hub last reported.
    liveRate(rails, token).catch(() => ZERO),
  ]);
  const rate = live > ZERO ? live : reported;
  return {balance, worth: rate > ZERO ? (balance * rate) / RATE_SCALE : null, principal};
}

/** The tUSD that an account on Bittensor holds, in the hub's 9 decimals. */
export async function tusdBalance(rails: Rails, account: string): Promise<bigint> {
  const value = await rails.hub.send('state_getStorage', [tusdBalanceKey(account)]);
  return littleEndian(typeof value === 'string' ? value : null);
}

/**
 * The credits that the rails have spent at a service for an address on the spoke's
 * chain, in total. The payer is the chain and the address together: the same address on
 * another chain has a total of its own.
 */
export async function creditsOf(
  rails: Rails,
  netuid: number,
  service: string,
  account: string,
): Promise<bigint> {
  const key = gammaSpentKey(netuid, service, rails.config.spoke.chainId, account);
  const value = await rails.hub.send('state_getStorage', [key]);
  return littleEndian(typeof value === 'string' ? value : null);
}

/** The least and the most of the stablecoin, in its own units, that one deposit can lock. */
export type DepositBounds = {least: bigint; most: bigint};

/**
 * What a deposit for `target` can be now. The portal keeps a copy of the limits of its
 * chain, in dollars, and refuses a deposit that does not fit them before the vault takes
 * the stablecoin.
 */
export async function depositBounds(rails: Rails, target: Target): Promise<DepositBounds> {
  // The portal counts in dollars with 9 decimals; the page in the stablecoin's units.
  const [least, most]: [bigint, bigint] = await rails.portal.depositBounds(destinationOf(target));
  return {least: (least + STABLE_SCALE - BigInt(1)) / STABLE_SCALE, most: most / STABLE_SCALE};
}

/**
 * What the hub would deliver for an order of `amount` (9 decimals) now.
 *
 * The portal takes an order only while it holds an order slot: the hub's promise to answer
 * one order. Without a slot the portal would refuse the order, so the quote says that. It
 * also says when the portal would refuse a deposit for the limits of its chain.
 */
export async function quote(
  rails: Rails,
  source: Source,
  amount: bigint,
  target: Target,
): Promise<Quote> {
  const [slots, bounds, hubQuote] = await Promise.all([
    rails.portal.orderSlots() as Promise<bigint>,
    source.kind === 'stable' ? depositBounds(rails, target) : null,
    quoteOrder(rails.hub, rails.config.hub.bridge, source, amount, target, rails.config.errors),
  ]);
  if (slots === ZERO) return {ok: false, reason: 'NoOrderSlot'};
  if (bounds) {
    // The quote counts in the hub's 9 decimals, the portal in the stablecoin's units.
    if (amount < bounds.least * STABLE_SCALE) return {ok: false, reason: 'BelowMinimumDeposit'};
    if (amount > bounds.most * STABLE_SCALE) return {ok: false, reason: 'DepositLimit'};
  }
  return hubQuote;
}

/** The order that a transaction sent, from its receipt. */
function orderOf(
  logs: readonly {address: string; topics: readonly string[]; data: string}[],
  portal: string,
): bigint {
  for (const log of logs) {
    // Only the portal's own event: a token or another contract of the transaction could
    // log an event of the same shape.
    if (log.address.toLowerCase() !== portal.toLowerCase()) continue;
    const parsed = PORTAL.parseLog({topics: [...log.topics], data: log.data});
    if (parsed?.name === 'OrderSent') return parsed.args.nonce as bigint;
  }
  throw new Error('The transaction sent no order.');
}

export type Sent = {nonce: bigint; hash: string; block: number};

/**
 * Lets the vault take `amount` dollars (6 decimals) of the signer's `coin`, if it may not
 * already.
 */
export async function approve(
  rails: Rails,
  signer: Signer,
  amount: bigint,
  coin: Stablecoin = defaultCoin(rails),
): Promise<boolean> {
  const vault = rails.config.contracts!.vault;
  const stable = new Contract(coin.address, ERC20_ABI, signer);
  const units = amount * coinScale(coin);
  const allowance: bigint = await stable.allowance(await signer.getAddress(), vault);
  if (allowance >= units) return false;
  // USDT and coins like it refuse to change one allowance to another that is not zero.
  if (allowance > BigInt(0)) await (await stable.approve(vault, BigInt(0))).wait();
  await (await stable.approve(vault, units)).wait();
  return true;
}

function deadline(ttlSeconds: number): number {
  return Math.floor(Date.now() / 1000) + ttlSeconds;
}

/** Locks `amount` dollars (6 decimals) of `coin` in the vault and orders `target`. */
export async function deposit(
  rails: Rails,
  signer: Signer,
  amount: bigint,
  target: Target,
  minOut: bigint,
  ttlSeconds: number,
  coin: Stablecoin = defaultCoin(rails),
): Promise<Sent> {
  const vault = new Contract(rails.config.contracts!.vault, VAULT_ABI, signer);
  // The deposit takes none of the chain's coin: the protocol pays the transport.
  const sent = await vault.deposit(
    coin.address,
    amount * coinScale(coin),
    destinationOf(target),
    minOut,
    deadline(ttlSeconds),
  );
  const receipt = await sent.wait();
  return {
    nonce: orderOf(receipt.logs, rails.config.contracts!.portal),
    hash: receipt.hash,
    block: receipt.blockNumber,
  };
}

/** Burns `amount` of a canonical token and orders `target`. */
export async function sell(
  rails: Rails,
  signer: Signer,
  token: Token,
  amount: bigint,
  target: Target,
  minOut: bigint,
  ttlSeconds: number,
): Promise<Sent> {
  const contract = new Contract(token.address, TOKEN_ABI, signer);
  const sent = await contract.sell(amount, destinationOf(target), minOut, deadline(ttlSeconds));
  const receipt = await sent.wait();
  return {
    nonce: orderOf(receipt.logs, rails.config.contracts!.portal),
    hash: receipt.hash,
    block: receipt.blockNumber,
  };
}

/** What the hub did with order `nonce`, and what the order delivered if it settled. */
export async function orderStatus(
  rails: Rails,
  nonce: bigint,
): Promise<{status: OrderStatus; amountOut: bigint}> {
  const {status, amountOut} = await receipt(rails.hub, rails.config.hub.bridge, nonce);
  return {status: STATUSES[Number(status)] ?? 'pending', amountOut};
}

/** The portal's payment in answer to order `nonce`, once it has arrived. */
export async function findAnswer(
  rails: Rails,
  nonce: bigint,
  fromBlock: number,
): Promise<Answer | null> {
  // A filter names every field of the event in order. `order` is the seventh.
  const filter = rails.portal.filters.Credited(null, null, null, null, null, null, nonce);
  const key = `${rails.config.contracts?.portal}:${nonce}`;
  const latest = await rails.spoke.getBlockNumber();
  // A public endpoint serves logs of a few blocks at a time, so the page reads them in
  // windows, and goes on next time from where it stopped.
  let start = Math.max(fromBlock, scannedTo.get(key) ?? 0);
  for (let window = 0; window < LOG_WINDOWS_PER_CALL && start <= latest; window++) {
    const end = Math.min(start + LOG_RANGE - 1, latest);
    const logs = await rails.portal.queryFilter(filter, start, end);
    for (const log of logs) {
      const parsed = PORTAL.parseLog({topics: [...log.topics], data: log.data});
      if (parsed?.args.answersOrder) {
        // The portal logs `Frozen` in the same transaction when it pays nothing.
        const receipt = await rails.spoke.getTransactionReceipt(log.transactionHash);
        let frozen = false;
        // What of this payment the vault did not pay at once: the portal owes it. A vault
        // that is stopped or out of its release limit pays nothing or a part, and the
        // portal logs no `PaymentDeferred` then: what was not paid is the credit less what
        // `StablePaid` says reached the recipient in the same transaction.
        let paid = ZERO;
        const recipient = String(parsed.args.to).toLowerCase();
        for (const entry of receipt?.logs ?? []) {
          if (entry.address.toLowerCase() !== log.address.toLowerCase()) continue;
          const event = PORTAL.parseLog({topics: [...entry.topics], data: entry.data});
          // A recipient listed after the answer arrived is frozen with nonce zero.
          if (
            event?.name === 'Frozen' &&
            (event.args.nonce === parsed.args.nonce ||
              (BigInt(event.args.nonce) === ZERO && String(event.args.to).toLowerCase() === recipient))
          ) {
            frozen = true;
          }
          if (event?.name === 'StablePaid' && String(event.args.to).toLowerCase() === recipient) {
            paid += BigInt(event.args.amount);
          }
        }
        const credited = BigInt(parsed.args.amount);
        const deferred = frozen || paid >= credited ? ZERO : credited - paid;
        return {
          frozen,
          // The portal counts in dollars with 9 decimals, as `stableOwed` reads it.
          deferred: deferred / STABLE_SCALE,
          amount: parsed.args.amount,
          refund: parsed.args.refund,
          hash: log.transactionHash,
          to: String(parsed.args.to),
          asset: Number(parsed.args.asset),
        };
      }
    }
    start = end + 1;
    scannedTo.set(key, start);
  }
  return null;
}

/** The most blocks that one log query spans: Base's public endpoint allows 200. */
const LOG_RANGE = 200;
/** The most log queries of one look for an answer. */
const LOG_WINDOWS_PER_CALL = 5;
/** For each order, the first block that no look for its answer has read yet. */
const scannedTo = new Map<string, number>();

/**
 * The stablecoin that the hub told the portal to pay `account` and the vault has not
 * released yet. The vault releases a limited amount in a period of time, so a large
 * payment arrives in parts.
 */
export async function stableOwed(rails: Rails, account: string): Promise<bigint> {
  // The portal counts in dollars with 9 decimals.
  return ((await rails.portal.owed(account)) as bigint) / STABLE_SCALE;
}

/**
 * Has the vault release what it can now of what it owes the signer, in each coin that
 * the portal keeps it for: zero is the coin the signer chose at the vault, 1.. the coins
 * of the vault's list.
 */
export async function claim(rails: Rails, signer: Signer): Promise<void> {
  const portal = rails.portal.connect(signer) as Contract;
  const to = await signer.getAddress();
  const coins = [0, ...stablesOf(rails.config).map((_, i) => i + 1)];
  const [total, ...read] = (await Promise.all([
    (rails.portal.owed(to) as Promise<bigint>).catch(() => null),
    ...coins.map((coin) => (rails.portal.owedIn(to, coin) as Promise<bigint>).catch(() => null)),
  ])) as (bigint | null)[];
  for (const [i, coin] of coins.entries()) {
    if ((read[i] ?? ZERO) > ZERO) await (await portal.claim(to, coin)).wait();
  }
  // An older portal can keep a debt under a number that names none of the vault's coins.
  // A read that failed says nothing about it.
  const known = read.reduce<bigint>((sum, part) => sum + (part ?? ZERO), ZERO);
  if (total !== null && !read.includes(null) && total > known) {
    throw new Error(
      'The vault still owes you a payment under a coin number that this page does not know. ' +
        'Collect it with `btcli bridge claim --coin-number`: the number is the `netuid` of the ' +
        "portal's `Credited` event for your address.",
    );
  }
}

/** A test deployment: gets the signer free `coin`, `amount` dollars if the coin mints. */
export async function faucet(
  rails: Rails,
  signer: Signer,
  amount: bigint,
  coin: Stablecoin = defaultCoin(rails),
): Promise<void> {
  if (coin.faucet && coin.faucet !== 'mint') {
    await (await new Contract(coin.faucet, DRIP_ABI, signer).drip()).wait();
    return;
  }
  const stable = new Contract(coin.address, FAUCET_ABI, signer);
  await (await stable.mint(await signer.getAddress(), amount * coinScale(coin))).wait();
}

/** The stablecoin's units as the hub counts them. */
export const toHubUnits = (stableAmount: bigint) => stableAmount * STABLE_SCALE;
