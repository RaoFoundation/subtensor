import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V601 Upgrade — Locked collateral and configurable fees',
  description:
    'Conviction-locked buy-long collateral, bounded wallet positions, configurable native and swap fees, and block-author fee payment.',
  alternates: {canonical: '/releases/v601-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V601 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Locked collateral and configurable fees · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Conviction-locked buy-long collateral</h2>
          <p>
            Buy-long positions can now use fully or partially conviction-locked alpha as collateral.
            Ordinary cash longs still reject locked alpha. A separate{' '}
            <code>BuyLongLockedCollateral</code> side table tracks the lock contributed by each
            position, leaving the existing <code>LongPosition</code> encoding unchanged.
          </p>
          <p>
            The accounting follows surviving locks through close, expiry, default, dissolution,
            interest, collateral reductions, and coldkey or hotkey migrations. Key swaps also
            preserve the atomic-work guard: an oversized lending re-key is rejected as{' '}
            <code>ColdkeySwapTooHeavy</code> before any state is mutated.
          </p>
          <h2 className={styles.subtitle}>A bounded position limit</h2>
          <p>
            The storage layout permits at most 256 positions per wallet across shorts, cash longs,
            and buy-longs. The active root-controlled limit defaults to 256 and accepts values from
            1 through 256, so governance can lower the limit without changing position encoding.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Native fees and swap costs</h2>
          <p>
            Root and sudo calls can now tune native weight and length fees, the minimum dynamic fee
            multiplier, the global swap-fee fallback, and coldkey and hotkey swap costs. Their
            defaults preserve the spec-600 behavior. A subnet fee override still takes precedence
            over the global swap fallback.
          </p>
          <p>
            Dynamic native weight fees use <code>TargetedFeeAdjustment</code> inside the release’s
            storage-backed floor wrapper. Quiet blocks can reduce the multiplier toward the floor;
            busy blocks return it toward the 1.0 maximum. If the multiplier reaches zero, an
            above-target block advances it by one representable quantum rather than trapping it
            there.
          </p>
          <p>
            Native, alpha-funded, and EVM transaction fees are paid to the block author. When the
            author cannot receive payment, the fee follows the global TAO-removal mode. Root-claim
            fee previews read <code>NextFeeMultiplier</code> so their estimates include dynamic
            congestion pricing.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Included performance and tooling changes</h2>
          <p>
            PRs #3515 and #3516 reuse identical AMM swap calculations and cache basket-trading
            state. PR #3514 supplies dynamic congestion fees, while #3517 restores the earlier
            transaction-fee handling. PR #3437 keeps documentation pages within the viewport in
            mobile Firefox. PR #3288 adds generated notes to deployed-runtime releases, and #3222
            supports validated function aliases in docs-preview bundles.
          </p>
          <h2 className={styles.subtitle}>Python and TypeScript SDKs</h2>
          <p>
            Python SDK 11.3.16 and bittensor-core 0.1.23 ship the spec-601 bindings. Generated
            clients expose the new fee storage and administrative calls. Coldkey-swap preflight now
            reads <code>TransactionFeeParameters.ColdkeySwapCost</code> at the preview block,
            falling back to the spec-600 <code>SubtensorModule.KeySwapCost</code> runtime constant
            when the storage value is absent. TypeScript descriptors have been regenerated from the
            same metadata snapshot.
          </p>
          <p>Wallets should sign with runtime spec 601 and transaction version 3.</p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
