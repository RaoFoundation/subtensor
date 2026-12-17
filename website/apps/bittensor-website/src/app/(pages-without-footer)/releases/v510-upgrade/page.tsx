import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';
import {FlowGate} from './FlowGate';

export const metadata: Metadata = {
  title: 'The V510 Upgrade — The Flow Gate',
  description:
    'How Bittensor measures demand for subnet alpha and uses credited flow to scale price-based emissions.',
  alternates: {canonical: '/releases/v510-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V510 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            The Flow Gate · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Introduction</h2>
          <p>
            Two subnets have the same moving price. On one, people buy alpha, lock their stake and
            spend gamma on services. On the other, holders sell into a shrinking pool. The{' '}
            <a className={styles.inline_link} href='/releases/v440-upgrade'>
              price gate introduced in V440
            </a>{' '}
            gives both the same weight. V510 brings flow back into Bittensor’s incentives so the two
            can earn different shares of emission.
          </p>
          <p>
            The flow gate asks how much TAO each subnet attracts and keeps relative to its peers.
            That determines how much of its price weight passes through the gate. A subnet with a
            high price can lose most of its emission as capital leaves. A subnet that attracts a
            sudden inflow still needs a competitive price to earn a large share.
          </p>
          <p>
            <strong>Activation.</strong> The upgrade starts every subnet’s counters at zero. The
            existing price gate stays in effect while history builds. We will turn on the flow gate
            through a root call. A separate root call enables the mature-only price. Both controls
            preserve the recorded history. The chart starts with both enabled.
          </p>
          <FlowGate />
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Where the gate sits</h2>
          <p>
            Rank eligible subnets by credited TAO, highest first. The chain uses the existing gate
            rank, <i>K</i>, as the midpoint. At that rank half the subnet’s price weight passes. At
            the proposed starting temperature of 50 and midpoint of 48, the gate passes about 60% at
            rank 28 and 40% at rank 68. Even at rank 133, about 15% of the price weight passes
            before normalization.
          </p>
          <p>
            The competition is relative. When capital leaves the network, a subnet with negative
            flow can still rank well by retaining more stake than its peers. When many teams attract
            capital, even positive flow can fall below the midpoint. Crossing zero has no special
            effect.
          </p>
          <pre className={styles.code_block}>{`Gate at rank r = 1 / (1 + exp((r − K) / T))
Emission price = moving price × max(0, 1 − pending TAO / pool TAO)
Weight         = emission price × gate at rank r
Emission share = weight / sum of all eligible weights`}</pre>
          <p>
            The temperature <i>T</i> controls how quickly emission falls around the midpoint. A
            smaller value makes a one-place change more consequential. Once two subnets sit well
            above the gate, their relative prices again explain most of the difference in their
            payouts. The final division allocates the full budget across the network.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>What counts as flow</h2>
          <p>
            Start with the TAO paid into a subnet’s pool and subtract the TAO taken out. Give older
            activity less weight. Then subtract the part of recent purchases still waiting to
            mature. The result is <strong>credited flow</strong>. Ordinary emission injections earn
            no credit. Stake held before measurement begins earns nothing just by aging, but selling
            it counts as an outflow.
          </p>
          <p>
            <strong>Staking.</strong> Buy 100 TAO of alpha. The pool receives 100 TAO and the full
            100 starts out waiting to mature. Credited flow starts at zero. The longer you hold, the
            more of the remaining purchase counts. A second clock gradually reduces the influence of
            old trades so an early lead fades.
          </p>
          <pre className={styles.code_block}>{`Credit from one ordinary purchase after t days
= TAO spent × exp(−t / 60) × (1 − exp(−t / 30))`}</pre>
          <p>
            At these settings, after 30 days about 61 TAO of the original 100 still carries weight.
            About 63% of that counts, giving the subnet roughly 38 credited TAO. The 30 and 60 days
            are exponential time constants. Neither is a deadline.
          </p>
          <p>
            <strong>Unstaking.</strong> The TAO paid out counts against flow immediately. Sell a
            quarter of your alpha and a quarter of your pending credit comes off the books too. Buy
            and immediately sell for the same amount and the two trades cancel. Transferring stake
            carries its history along.
          </p>
          <p>
            <strong>Conviction.</strong> A lock limits how quickly the holder can leave. The gate
            recognizes that commitment up front. At the proposed settings, locking a fresh 100 TAO
            purchase credits about 68 TAO immediately. Even a perpetual lock can enter the unlock
            schedule, so both lock types use that schedule for their base credit. Only the remaining
            uncredited portion can accelerate.
          </p>
          <p>
            <strong>Alpha burns and gamma.</strong> Burning purchased alpha removes the option to
            sell it later. The remaining purchase credit matures immediately. A direct gamma
            purchase that buys and burns alpha counts the actual TAO spent once. Converting existing
            stake to gamma releases its pending credit without counting a second purchase. Sending
            or spending that gamma adds no further credit.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Why lending and shorting matter</h2>
          <p>
            When a team holds most of the alpha, a skeptic who owns none has little way to sell.
            Shorting lets that skeptic borrow exposure and sell into the pool. The sale takes TAO
            out, and the gate records that outflow immediately. A defended price can now coexist
            with weak flow, and the gate sees both.
          </p>
          <p>
            Closing a short buys alpha back. The return earns credit gradually, subject to a cap
            tied to the original outflow and its age. A quick open and close cannot manufacture
            instant positive flow. A cash loan follows the same principle when TAO leaves and comes
            back. A long financed entirely inside the pool brings in no outside principal.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>A high price in a shallow pool</h2>
          <p>
            A small purchase can move the price of a new subnet sharply. Its stake takes time to
            mature, but a subnet can still rank well with little flow if many peers have outflows.
            That leaves a second question. How much of the price rests on capital that just arrived?
          </p>
          <p>
            When the mature-only price is enabled, the chain discounts the moving price by the share
            of the pool’s TAO still waiting to mature. The initial TAO deposited to open the pool
            starts maturing at registration on the same schedule as an ordinary stake. It never adds
            to or subtracts from credited flow. If 40 of 100 TAO are pending, a moving price of
            0.010 TAO per alpha contributes 0.006 to the emission calculation. The adjustment can
            take the price weight down to zero. It leaves the market price and its moving average
            intact. Turn it off in the chart to isolate the effect of flow rank.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Following the rollout</h2>
          <p>
            Subnet teams can track their rank alongside their moving price. Indexers can read{' '}
            <code>subnetInfo_getCreditedFlow</code> for the start block, activation flag, net flow,
            unmatured amount and credited flow. A populated counter alone does not mean the gate is
            active.
          </p>
          <a
            className={styles.paper_link}
            href='https://github.com/RaoFoundation/subtensor/pull/3501'
          >
            Read the V510 proposal
          </a>
        </section>
        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V510 raises <code>spec_version</code> from <strong>508</strong> to <strong>510</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
          <p>
            See the{' '}
            <a className={styles.inline_link} href='/releases/v508-upgrade'>
              V508 release notes
            </a>{' '}
            for the prior release.
          </p>
        </section>
        <section className={styles.section} id='sdk'>
          <h2 className={styles.subtitle}>SDK</h2>
          <p>
            Python SDK <strong>11.3.15</strong> and bittensor-core <strong>0.1.22</strong> are the
            paired releases for runtime 510. The TypeScript SDK intent and policy catalogs are
            regenerated from the Rust core so <code>open_short_with_root_stake</code> is a typed
            intent.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
