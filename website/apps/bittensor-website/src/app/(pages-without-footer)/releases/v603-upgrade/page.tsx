import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V603 Upgrade — Credited flow short cover and circular gamma fixes',
  description:
    'Closing or defaulting a short restores credited flow immediately, and emission-funded gamma sales no longer cancel pending inflows. Pending covers stay out of reported U or R (still counting toward the short open-interest cap), cover credit is capped at 100% of the remaining opening debit, and circular gamma routing cannot mint credited flow from pending inflows.',
  alternates: {canonical: '/releases/v603-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V603 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Credited flow short cover and circular gamma fixes · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Overview</h2>
          <p>
            V603 advances the runtime from spec 602 to spec 603 while keeping transaction version 3.
            It builds directly on the{' '}
            <a className={styles.inline_link} href='/releases/v602-upgrade'>
              V602 upgrade
            </a>{' '}
            and fixes credited-flow accounting for short closes and defaults (issue #3564) plus
            emission-funded circular gamma routing: a finished short round trip no longer looks like
            weeks of outflow, and two subnets cannot mint credited flow by spending emissions on each
            other&apos;s gamma against pending inflows.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Short covers restore credited flow</h2>
          <p>
            Opening a short still debits <code>FlowNet</code> immediately, so credited flow{' '}
            <code>R</code> falls while the short is open. Closing or defaulting it credits the cover
            amount to <code>FlowNet</code> and restores <code>R</code> at once, matching cash-borrow
            long repayment. Pending covers remain in storage and still count toward the short
            open-interest cap, but they no longer enter reported unmatured <code>U</code> or subtract
            from <code>R</code>.
          </p>
          <p>
            Cover credit is clamped to at most 100% of the remaining opening debit for both{' '}
            <code>flow_cover</code> and <code>flow_borrow_repay</code>, even if{' '}
            <code>FlowCoverCapBps</code> is set above 10,000. No storage migration is required: at
            upgrade, each subnet&apos;s credited flow rises by its current pending covers. The flow
            gate stays off until root enables it.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Circular gamma cannot mint credited flow</h2>
          <p>
            Emission-funded gamma conversion sells source alpha for TAO and burns target alpha. The
            target still receives immediate credited flow via <code>flow_gamma</code>. The source
            sale now debits <code>FlowNet</code> with <code>flow_borrow_out</code> — the same helper
            lending mint/sell uses — so it lowers <code>R</code> without retiring pending{' '}
            <code>U.withheld</code>. Two subnets that each hold pending inflows and spend emissions
            on each other&apos;s gamma therefore net to about zero credited flow (fees may leave a
            small negative), instead of both gaining the spent amount.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Pool-depth emission ramp</h2>
          <p>
            V603 adds a root-settable hyperparameter <code>FlowPriceLiquidityK</code> (
            <code>u64</code> in rao TAO, defaulting to <code>0</code> so it is an exact no-op until
            enabled via <code>AdminUtils.sudo_set_flow_price_liquidity_k</code> at{' '}
            <code>call_index 164</code>). When <code>K &gt; 0</code>, Stage-1 effective price scales
            by <code>SubnetTAO / (SubnetTAO + K)</code> alongside the maturity discount{' '}
            <code>FlowPriceMaturityLambda</code>: for <code>lambda = 1</code>,{' '}
            <code>p_eff = moving_price × (SubnetTAO − min(U, SubnetTAO)) / (SubnetTAO + K)</code>{' '}
            (and <code>0</code> when <code>SubnetTAO = 0</code>), preserving flash-buy resistance
            because adding equal amounts to <code>SubnetTAO</code> and unmatured <code>U</code>{' '}
            cannot grow the numerator.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>What to do</h2>
          <p>
            Wallets and indexers that read <code>getCreditedFlow</code> /{' '}
            <code>getAllCreditedFlow</code> should treat reported <code>U</code> as unmatured liquid
            stake (<code>withheld</code>) only. Pending short covers are still visible through
            lending open-interest views. Sign with runtime spec 603 and transaction version 3.
          </p>
          <p>
            The paired Python SDK release is <code>bittensor</code> <code>11.3.18</code> with{' '}
            <code>bittensor-core</code> <code>0.1.25</code>, which adds generated bindings for{' '}
            <code>AdminUtils.sudo_set_flow_price_liquidity_k</code> (<code>call_index 164</code>)
            and <code>SubtensorModule.FlowPriceLiquidityK</code>.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
