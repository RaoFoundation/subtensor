import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';
import {FlowGate} from '../v509-upgrade/FlowGate';

export const metadata: Metadata = {
  title: 'The V600 Upgrade — Flow rank and pool size',
  description: 'How the size of a subnet’s TAO reserve affects its flow rank and emission weight.',
  alternates: {canonical: '/releases/v600-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V600 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Flow rank and pool size · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Why divide by the square root of the reserve?</h2>
          <p>
            The{' '}
            <a className={styles.inline_link} href='/releases/v509-upgrade'>
              V509 flow gate
            </a>{' '}
            ranks subnets by signed credited TAO. V600 divides that flow by the square root of{' '}
            <code>SubnetTAO</code>, the current TAO reserve used for matured pricing. Higher scores
            rank first.
          </p>
          <p>
            Raw flow favors large pools. A pool with a million TAO in reserve can attract 1,000
            credited TAO with demand equal to just 0.1% of its depth. It outranks a 10,000 TAO pool
            that attracts 200 TAO, even though that inflow represents 2% of the smaller pool’s
            depth.
          </p>
          <p>
            Ranking by percentage alone gives tiny pools too much influence. A pool with 100 TAO in
            reserve needs only 5 TAO to reach 5% and outrank both pools.
          </p>
          <p>
            The square root gives weight to both the capital committed and the depth of the pool. A
            pool 100 times as deep needs 10 times the inflow to tie. In this example, the middle
            pool attracts enough capital relative to its size to take first place.
          </p>
          <pre
            className={styles.code_block}
          >{`Reserve (TAO)   Credited TAO   Flow / reserve   V600 score
    1,000,000          1,000            0.1%          1
       10,000            200            2.0%          2
          100              5            5.0%          0.5`}</pre>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Outflows, empty pools and ties</h2>
          <p>
            Positive flow ranks above zero and negative flow ranks below it. For the same outflow,
            the deeper pool ranks higher because the loss is smaller relative to its depth. At zero
            reserve, positive flow ranks first and negative flow ranks last. Zero flow scores zero
            at any reserve. Lower netuid wins every tie.
          </p>
          <p>
            The runtime compares signs first. For two flows of the same sign, it squares each flow’s
            magnitude and multiplies by the other pool’s reserve. The larger product wins for
            positive flows and the smaller one wins for negative flows. These exact integer
            comparisons require no floating point or square root.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>What changes for subnet owners and indexers</h2>
          <p>
            Read-only views show the new ranks even when the flow gate is off. When it is on, rank
            determines the multiplier on each subnet’s price weight. Eligibility stays the same.
            Only emission-eligible subnets with emissions enabled and positive weight after the
            price stage receive a rank.
          </p>
          <p>
            Credited TAO, its counters, bonuses, maturity and the price gate are unchanged.{' '}
            <code>EmissionBarRank</code> still sets the midpoint and the default temperature remains
            50. The upgrade preserves existing settings. The defaults remain price gate on, maturity
            discount zero and flow gate off.
          </p>
          <p>
            Wallets should sign with runtime spec 600 and transaction version 3. The runtime API
            signatures are unchanged.
          </p>
          <p>
            The replay below starts with all three stages active and the full maturity discount. Its
            controls let you compare settings using the same historical pools.
          </p>
          <FlowGate />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
