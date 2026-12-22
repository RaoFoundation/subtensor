import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';
import layout from '../v495-upgrade/page.module.css';

export const metadata: Metadata = {
  title:
    'V499 — Canonical Rails: tUSD, the TAO/tUSD Pool, Validator Baskets and the Bridge to Base',
  description:
    'Pay USDC from a wallet on Base and get canonical TAO, a subnet token, a validator basket ' +
    'or service credits. Every token is backed on Bittensor. Everything ships switched off.',
  alternates: {canonical: '/releases/canonical-rails'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={`${styles.page_container} ${layout.page}`}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>Canonical Rails</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 499 · Python SDK 11.3.9 · tUSD · the TAO/tUSD pool · index hotkeys ·
            validator baskets · the bridge to Base
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>What it is</h2>
          <p>
            The canonical rails connect a stablecoin on another chain to Bittensor. A person pays
            USDC from a wallet on Base and gets one of four things: canonical TAO, the token of a
            subnet, the token of a validator basket, or credits at a service of a subnet. The wallet
            can have a key or be a contract. Bittensor settles each order, and every token redeems
            there. If Bittensor cannot give at least the minimum that the order names, the person
            gets the USDC back in full.
          </p>
          <pre className={styles.code_block}>
            <code>{`USDC  <->  tUSD  <->  TAO  <->  subnet alpha  ->  service credits
                       ^
                       +---->  validator basket (TAO staked on root)`}</code>
          </pre>
          <p>
            The payer needs USDC and the gas of its own transaction on Base. It pays nothing else:
            the protocol pays to carry each message between the chains, in both directions.
          </p>
          <p>This release is runtime spec version 499.</p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>What ships</h2>
          <ol className={`${styles.list} ${layout.ordered}`}>
            <li>
              <strong>tUSD</strong>, the dollar on Bittensor (pallet <code>Tusd</code>). It is a
              native asset that any account can hold and transfer. An approved bridge mints one tUSD
              for each USDC that its vault on the other chain holds, and burns it when the USDC
              leaves. Root approves a bridge and sets its mint cap.
            </li>
            <li>
              <strong>The TAO/tUSD pool</strong> (pallet <code>LiquidityBook</code>). It is the one
              place where tUSD and TAO trade, on Liquidity Book&apos;s bins of 0.2% each. Root
              enables it, and it opens at the oracle&apos;s price. Anyone adds liquidity to the bins
              of their choice and removes it at any time. The base fee is 0.3% and a variable fee
              grows with volatility; all of it goes to the liquidity providers. One swap pays in at
              most 2% of a reserve. The interest that the vaults on other chains earn becomes the
              protocol&apos;s own liquidity in the pool.
            </li>
            <li>
              <strong>The index hotkey</strong>. Each subnet has one hotkey that has no key, no
              registration and no UID. The alpha behind a subnet token is staked there. The index
              hotkey lends its stake weight to the eight validators with the highest dividends, at
              most 25% each, by a fixed rule that nobody chooses. Its take is zero, so its stakers
              keep all that it earns, less the childkey take of each validator.
            </li>
            <li>
              <strong>The bridge contracts on Base</strong>. A portal takes the orders. A vault that
              cannot be upgraded holds the USDC and releases a limited amount in a period of time.
              Canonical TAO and the token of each subnet are ERC-20 tokens. A subnet token does not
              rebase: one token is worth more alpha as its stake earns. A 48-hour timelock behind a
              multisig owns the contracts, and a guardian can only pause. Nothing of the bridge runs
              in Bittensor&apos;s EVM: the bridge validators carry the orders to the hub (pallet{' '}
              <code>Rails</code>).
            </li>
            <li>
              <strong>Validator baskets</strong>. Each root validator has a basket, which the hub
              opens and lists by itself: TAO staked at that validator, named &ldquo;beta&rdquo; and
              the validator&apos;s identity. Its token on Base does not rebase: one token is worth
              more TAO as the stake earns. A holder sells it for TAO, tUSD or the stablecoin. A
              basket whose validator leaves root takes sales only.
            </li>
            <li>
              <strong>Credits in one step</strong>. A deposit for credits becomes credit at the
              service in one transaction on Bittensor, or the USDC returns. The credit belongs to
              the payer&apos;s address on the chain that it paid on. A spend emits the new event{' '}
              <code>GammaSpentV2</code>, which names that payer. A spend by a hotkey emits{' '}
              <code>GammaSpent</code> too, as before.
            </li>
            <li>
              <strong>Limits</strong>. Each chain has limits in dollars on what its bridges carry:
              the most of one message, an hourly rate for the chain, for each subnet and for each
              basket, the least deposit, and a cap on the USDC in escrow. They start at 2,000
              dollars a message, 5,000 dollars an hour and 50,000 dollars in escrow. Root raises
              them.
            </li>
            <li>
              <strong>Bridge validators</strong>. The node&apos;s offchain worker attests the orders
              from Base and signs the hub&apos;s answers, with a bridge key that root registers. An
              order or an answer needs the threshold of them, more than two thirds. The node can also
              relay the answers to Base: <code>--rails-relayer</code>, off by default.
            </li>
            <li>
              <strong>btcli</strong>, in Python SDK <strong>11.3.9</strong> (with{' '}
              <code>bittensor-core</code> <strong>0.1.16</strong>). <code>btcli bridge</code> has{' '}
              <code>deposit</code>, <code>sell</code>, <code>status</code>, <code>exit</code>,{' '}
              <code>claim</code>, <code>flush</code>, <code>transfer</code>, <code>balance</code>,{' '}
              <code>tokens</code>, <code>baskets</code>, <code>limits</code> and <code>list</code>.{' '}
              <code>btcli pool</code> has <code>show</code>, <code>quote</code>, <code>swap</code>,{' '}
              <code>add</code> and <code>remove</code>. <code>bittensor.http_auth_evm</code> lets a
              subnet service verify a request that a payer on Base signed.
            </li>
            <li>
              <strong>The swap page</strong>, at{' '}
              <Link className={styles.inline_link} href='/swap'>
                /swap
              </Link>
              . It buys and sells from the browser. It has no backend: the wallet talks to the two
              chains.
            </li>
          </ol>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>What is live after the upgrade</h2>
          <p>
            Nothing, until root acts. The upgrade adds the three pallets, and everything starts
            switched off. Root adds the bridge to Base with a mint cap, registers the bridge
            validators, enables the bridge and the pool, and starts the bridge. From then on the hub
            opens and lists the markets of the subnets that qualify and a basket for each root
            validator by itself. Until then no tUSD exists, the pool takes no swap, and no subnet has
            an index hotkey. One thing
            changes at once: a spend of gamma emits <code>GammaSpentV2</code> next to{' '}
            <code>GammaSpent</code>.
          </p>
          <p>
            The upgrade starts one measurement. In the idle time of the next blocks, the chain reads
            every list of childkey parents once and records the length of the longest. An index
            hotkey reads the lists of the validators that it may lend to, and this number bounds
            that work. No index hotkey opens before the measurement ends.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>What to do</h2>
          <ol className={`${styles.list} ${layout.ordered}`}>
            <li>
              <strong>Wallets and indexers.</strong> Refresh the runtime metadata. The pallets{' '}
              <code>Tusd</code>, <code>LiquidityBook</code> and <code>Rails</code> are new, with
              their calls, events and storage.
            </li>
            <li>
              <strong>Validators.</strong> Nothing changes until the market of your subnet opens.
              Then the index hotkey lends to the eight validators with the highest dividends that
              qualify. A validator qualifies if its childkey take is not above the highest delegate
              take, and if it has room for one more parent. No signature is needed.
            </li>
            <li>
              <strong>Validator node operators.</strong> Give your node a bridge key and the RPC
              of Base before the bridge opens. See{' '}
              <Link className={styles.inline_link} href='/docs/guides/bridge-validators'>
                run a bridge validator
              </Link>
              .
            </li>
            <li>
              <strong>Services that take credits.</strong> <code>GammaSpent</code> stays as it is.
              To take payers from another chain, read <code>GammaSpentV2</code> and keep one account
              for each chain and address. See{' '}
              <Link className={styles.inline_link} href='/docs/guides/signed-requests'>
                signed requests
              </Link>{' '}
              for how such a payer signs, with a key or with a contract wallet.
            </li>
            <li>
              <strong>Whoever operates the rails.</strong> Run a relayer and keep its account on
              Base funded: it pays the gas of every answer. A program that harvests what the
              stake earns keeps the tokens&apos; worth current. See{' '}
              <Link className={styles.inline_link} href='/docs/guides/bridge-operations'>
                operate the bridge
              </Link>
              .
            </li>
          </ol>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>Try it on your machine</h2>
          <p>
            The repository has a rig with two chains and the transport between them. It runs every
            flow end to end, and it serves the swap page against them.
          </p>
          <pre className={styles.code_block}>
            <code>{`just rails-up      # a localnet, anvil as Base, Hyperlane, the contracts, two subnets
just rails-e2e     # every flow, checked on both chains
just rails-page    # the swap page at http://localhost:3000/swap
just rails-down`}</code>
          </pre>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/docs/guides/rails'>
              guide to the canonical rails
            </Link>{' '}
            for each command, the{' '}
            <Link className={styles.inline_link} href='/docs/design/canonical-rails'>
              design document
            </Link>{' '}
            for how each part works, and{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3373'
            >
              PR #3373
            </Link>{' '}
            for the audit notes.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
