import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';
import {FlowGate} from './FlowGate';

export const metadata: Metadata = {
  title: 'The V601 Upgrade — The Flow Gate',
  description:
    'How Bittensor measures demand for subnet alpha and uses credited flow to scale price-based emissions.',
  alternates: {canonical: '/releases/v601-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V601 Upgrade</h1>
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
            gives both the same weight. V601 brings flow back into Bittensor’s incentives so the two
            can earn different shares of emission.
          </p>
          <p>
            V509 keeps the price gate and adds a second gate for credited flow. A high price still
            matters. So does the subnet’s ability to attract and retain TAO. A strong flow rank can
            only scale the weight that passes the price gate.
          </p>
          <p>
            <strong>Activation.</strong> At upgrade, the price gate stays on, the maturity discount
            starts at zero and the flow gate stays off. The chain begins recording flow immediately.
            Separate root calls control each stage without resetting that history. We will enable
            the flow gate separately. The preview shows all three stages active, with the full
            maturity discount.
          </p>
          <FlowGate />
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>How the two gates work together</h2>
          <p>
            <strong>1. Matured price.</strong> Start with the subnet’s moving price. The maturity
            setting, λ, determines how much to discount for recent purchases and initial pool
            funding still waiting to mature. At λ = 0 the price is unchanged. At λ = 1 the full
            pending fraction comes off, up to 100%. For existing pools, initial funding ages from
            registration.
          </p>
          <p>
            <strong>2. Price gate.</strong> Every 360 blocks, the chain sets the bar at the
            48th-highest positive price share. A subnet at the bar keeps half its weight. At twice
            the bar it keeps about 89%. At half the bar it keeps about 11%. The gate uses the price
            after the maturity adjustment.
          </p>
          <p>
            <strong>3. Flow gate.</strong> Rank the subnets that still have weight by credited TAO,
            highest first. At rank 48, half of the remaining weight passes. With temperature 50,
            about 60% passes at rank 28 and 40% at rank 68. Lower temperatures sharpen the
            transition. A subnet can rank well even with negative flow if others lose more TAO.
          </p>
          <pre className={styles.code_block}>{`Pending fraction = min(pending TAO / pool TAO, 1)
Matured price    = moving price × max(0, 1 − λ × pending fraction)
Price gate       = 1 / (1 + (bar / price share)³)
Flow gate        = 1 / (1 + exp((flow rank − 48) / T))

Weight           = matured price × price gate × flow gate
Emission share   = weight / sum of all eligible weights`}</pre>
          <p>
            Price share is the matured price divided by the sum of eligible matured prices. A
            disabled gate passes all its input. If a subnet sits at both midpoints, half times half
            leaves 25% of its starting weight. The chain then divides each weight by the total so
            the emission shares add up to 100%.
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
            <strong>Unstaking.</strong> The TAO paid out counts against flow immediately. Sales
            reduce the subnet’s pending purchases first, up to the TAO paid out. When a validator
            sells alpha from a basket, the subnet loses flow. A purchase for another subnet starts
            maturing there. Transfers within the same subnet leave its total unchanged.
          </p>
          <p>
            <strong>Conviction.</strong> A lock limits how quickly the holder can leave. The gate
            recognizes some of that commitment up front, up to the pending balance. At the proposed
            settings, locking a fresh 100 TAO purchase credits about 68 TAO immediately. Even a
            perpetual lock can enter the unlock schedule, so both lock types use that schedule for
            their base credit. Only the remaining uncredited portion can accelerate.
          </p>
          <p>
            <strong>Alpha burns and gamma.</strong> Burning purchased alpha removes the option to
            sell it later. The burn releases pending credit up to the TAO the alpha could fetch in
            the pool. A direct gamma purchase that buys and burns alpha counts the actual TAO spent
            once. Converting existing stake to gamma releases its pending credit without counting a
            second purchase. Sending or spending that gamma adds no further credit.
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
            When the matured price is enabled, the chain discounts the moving price by the share of
            the pool’s TAO still waiting to mature. The initial TAO deposited to open the pool
            starts maturing at registration on the same schedule as an ordinary stake. It never adds
            to or subtracts from credited flow. If 40 of 100 TAO are pending, a moving price of
            0.010 TAO per alpha contributes 0.006 to the emission calculation. The adjustment can
            take the price weight down to zero. It leaves the market price and its moving average
            intact. Turn it off in the chart to compare both gates using the original moving price.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Following the rollout</h2>
          <p>
            The three controls are <code>FlowPriceMaturityLambda</code> (initially 0),{' '}
            <code>PriceGateEnabled</code> (on) and <code>FlowGateEnabled</code> (off). The design
            keeps the root selling decision separate, using the sum of undiscounted moving prices
            for that check.
          </p>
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
            Read the V601 proposal
          </a>
        </section>
        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V601 raises <code>spec_version</code> from <strong>600</strong> to <strong>601</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
          <p>
            See the{' '}
            <a className={styles.inline_link} href='/releases/v600-upgrade'>
              V600 release notes
            </a>{' '}
            for the prior release.
          </p>
        </section>
        <section className={styles.section} id='sdk'>
          <h2 className={styles.subtitle}>SDK</h2>
          <p>
            Python SDK <strong>11.3.16</strong> and bittensor-core <strong>0.1.23</strong> are the
            paired releases for runtime 601. The TypeScript SDK intent and policy catalogs are
            regenerated from the Rust core so <code>open_short_with_root_stake</code> is a typed
            intent.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
