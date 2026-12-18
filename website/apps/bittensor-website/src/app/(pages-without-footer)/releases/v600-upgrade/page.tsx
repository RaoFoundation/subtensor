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
          <h2 className={styles.subtitle}>How pool size changes rank</h2>
          <p>
            V600 changes how the{' '}
            <a className={styles.inline_link} href='/releases/v509-upgrade'>
              V509 flow gate
            </a>{' '}
            ranks subnets. Divide signed credited TAO by the square root of the subnet’s current TAO
            reserve, the same reserve used for matured pricing. Higher scores rank first.
          </p>
          <p>
            A subnet with 10 credited TAO and a reserve of 100 TAO ties one with 20 credited TAO and
            a reserve of 400 TAO. The lower subnet ID wins the tie. For equal positive flow, the
            smaller pool ranks higher. For equal negative flow, the larger pool ranks higher.
          </p>
          <p>
            Only emission-eligible, enabled subnets with positive weight after the price stage
            receive a rank. Among them, an empty pool with positive flow ranks first and one with
            negative flow ranks last. Zero flow always scores zero.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>What changes for subnet owners and indexers</h2>
          <p>
            The upgrade preserves credited flow history, bonuses and gate settings. Rank views use
            the new score immediately, even with the flow gate off. When the gate is on, the new
            rank determines which multiplier applies to each subnet’s price weight. The midpoint and
            temperature stay the same.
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
