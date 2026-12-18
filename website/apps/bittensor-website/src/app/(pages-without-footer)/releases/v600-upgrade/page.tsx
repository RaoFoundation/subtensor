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
          <h2 className={styles.subtitle}>Stage 3 · Flow gate</h2>
          <p>
            The price calculation and price gate set each subnet’s starting weight. In Stage 3, the
            flow gate uses rank to decide how much of that weight passes. V600 changes how subnets
            rank. It uses signed credited TAO and the same reserve as matured pricing,{' '}
            <code>SubnetTAO</code>.
          </p>
          <h2 className={styles.subtitle}>Why pool size matters</h2>
          <p>
            The flow gate rewards subnets that attract and retain TAO. A withdrawal of 100 TAO
            matters more to a pool holding 1,000 TAO than to one holding 100,000. Ranking by raw TAO
            alone treats those withdrawals equally. Dividing by the full reserve gives very small
            pools a large advantage for modest inflows. The square root balances the amount of TAO
            retained with the size of the pool.
          </p>
          <p>
            <strong>Ranking score = credited TAO ÷ √(current pool TAO)</strong>
          </p>
          <p>
            Consider two subnets with the same credited flow of −100 TAO. With 1,000 TAO in reserve,
            the score is −3.16. With 100,000 TAO, it is −0.32. The larger pool ranks higher. With
            +100 TAO of credited flow, the smaller pool ranks higher. A 100-fold difference in pool
            size changes the magnitude of the score tenfold.
          </p>
          <p>
            Only the order used by the flow gate changes. Credited TAO stays in TAO. The gate uses
            rank, and the price calculation and both gates still determine the final emission share.
            A higher rank alone does not guarantee a larger payout.
          </p>
          <p>
            Adjusting for pool size cannot prove that a subnet earns revenue from customers, prevent
            all manipulation or solve inactivity.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>How inflows compare</h2>
          <p>
            Raw TAO favors large pools. A 0.1% inflow on a million TAO amounts to 1,000 TAO. That
            beats a 2% inflow on 10,000 TAO, which brings in 200 TAO. Ranking by percentage alone
            puts a pool with just 5 TAO of inflow on 100 TAO ahead of both. The square root gives
            these pools scores of 1, 2 and 0.5. The middle pool ranks first.
          </p>
          <p>
            Sustained demand through retained stake, qualifying locks and gamma purchases can offset
            selling pressure. Stake earns credit as it matures. Locking existing stake gives no
            immediate credit. Buying and locking in one call with <code>add_stake_and_lock</code>{' '}
            earns an extra bonus only when enabled. TAO spent buying gamma counts once. Spending
            that gamma adds no further credit.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>How the runtime orders subnets</h2>
          <p>
            Eligibility stays the same. Only emission-eligible subnets with emissions enabled and
            positive weight after the price stage receive a rank. Positive scores rank above zero
            and zero ranks above negative scores. With an empty pool, positive flow ranks first,
            negative flow ranks last and zero flow still scores zero. Lower netuid wins every tie.
          </p>
          <p>
            The runtime compares signs first. For two flows of the same sign, it squares each flow’s
            magnitude and multiplies by the other pool’s reserve. The larger product wins for
            inflows and the smaller one wins for outflows. These exact integer comparisons need no
            floating point or square root.
          </p>
          <p>
            Read-only views show the new ranks even when the flow gate is off. The upgrade preserves
            existing settings, credited TAO and its counters, the price gate, maturity rules,
            bonuses and the <code>EmissionBarRank</code> midpoint.
          </p>
          <p>
            By default the price gate is on, the flow gate is off and temperature is 50. The
            maturity discount (<code>FlowPriceMaturityLambda</code>), lock bonus (
            <code>FlowLockBonusBps</code>), burn bonus (<code>FlowBurnBonusBps</code>) and pool
            liquidity tax (<code>PoolLiquidityTaxBps</code>) all default to zero.
          </p>
          <p>
            Wallets should sign with runtime spec 600 and transaction version 3. The runtime API
            signatures are unchanged.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Explore the rankings</h2>
          <p>
            Select a subnet to see its credited TAO, reserve and score. Sort by credited TAO, then
            by ranking score to see how pool size changes the order.
          </p>
          <FlowGate />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
