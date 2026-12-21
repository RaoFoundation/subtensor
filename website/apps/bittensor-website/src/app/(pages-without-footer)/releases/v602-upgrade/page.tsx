import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V602 Upgrade — Direct basket redemption and runtime fixes',
  description:
    'Direct beta-basket redemption, epoch-aggregated pool tax events, free close_gamma_deposit, MEV Shield skipped-slot fix, basket read and registration-decay fixes, and Python/TypeScript SDK updates.',
  alternates: {canonical: '/releases/v602-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V602 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Direct basket redemption and runtime fixes · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Overview</h2>
          <p>
            V602 advances the runtime from spec 601 to spec 602 while keeping transaction version 3.
            It builds directly on the{' '}
            <a className={styles.inline_link} href='/releases/v601-upgrade'>
              V601 upgrade
            </a>{' '}
            (conviction-locked buy-long collateral, bounded wallet positions, storage-backed native
            and swap fees, dynamic congestion pricing, and block-author fee payment) and integrates
            direct beta-basket redemption together with the runtime, MEV Shield, node, and SDK fixes
            from PRs #3507, #3506, #3504, #3499, #3498, #3496, and #3494.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Direct beta-basket redemption</h2>
          <p>
            PR #3507 adds <code>SubtensorModule::redeem_basket</code> (call index 182, keeping 180
            reserved for <code>add_stake_and_lock</code> and 181 for{' '}
            <code>subnet_owner_remark</code>). Holders can burn an exact raw beta share
            count—or all owed shares when passing <code>None</code>—from a single validator’s basket
            and receive realized TAO directly into their free balance, leaving root stake, the root
            withdrawal hold, and separately owed deferred dividends untouched.
          </p>
          <p>
            The extrinsic emits <code>BasketRedeemed</code>, sits in{' '}
            <code>StakeManagementCalls</code> for proxy classification, matches staking fee discount
            parity, unconditionally rolls back zero-payout wallet redemptions, and cleans up
            basket-only <code>StakingHotkeys</code> entries on root hotkey swaps (accounting 5 reads
            and 5 writes per migrated row). <code>BetaBasketRuntimeApi</code> v6 adds{' '}
            <code>get_basket_redeem_preview</code>, backed by the same redemption transition under a
            rollback overlay.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Runtime, MEV Shield, and node fixes</h2>
          <p>
            <strong>Epoch pool-tax events (PR #3504).</strong> <code>PendingPoolLiquidityTax</code>{' '}
            accumulates per-block pool liquidity tax burns and emits one{' '}
            <code>PoolLiquidityTaxed</code> summary per subnet epoch (keeping existing event fields
            unchanged). Pending totals flush on subnet dissolution and pruning and clear defensively
            on netuid reuse.
          </p>
          <p>
            <strong>Free direct deposit closure (PR #3498).</strong> Successful direct{' '}
            <code>close_gamma_deposit</code> calls refund their transaction fee (
            <code>Pays::No</code>). Failed calls and wrapped calls (such as batches or proxies)
            continue to pay fees.
          </p>
          <p>
            <strong>MEV Shield skipped-slot fix (PR #3499).</strong> Proposers now compare shielded
            carriers against the node’s own current encapsulation key instead of{' '}
            <code>PendingKey</code>, and call <code>pending_iterator.report_invalid</code> when
            skipping so dependent transactions from the same sender stay in the pool instead of
            being evicted as future. Localnet scripts and Dockerfiles also start the fourth Aura
            authority to match the local chain spec.
          </p>
          <p>
            <strong>Correctness and performance (PRs #3506 and #3494).</strong> Basket read APIs
            include <code>HotkeySwapBasketCredits</code> alongside <code>StakingHotkeys</code>,
            claim previews and metagraph checks are corrected, the registration decay factor is
            cached while skipping at-floor subnets, and node startup converts SQLite{' '}
            <code>cache_size</code> to KiB and parses <code>--sealing interval=&lt;ms&gt;</code>.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Python and TypeScript SDKs</h2>
          <p>
            Python SDK 11.3.16 and bittensor-core 0.1.23 remain the unpublished paired release for
            spec 602, carrying forward the spec-601 fee/position bindings and preflight checks. They
            add the <code>redeem_basket</code> intent, <code>basket_redeem_preview</code> read,{' '}
            <code>btcli root redeem</code>, and <code>btcli query basket-redeem-preview</code>; route
            bare 40-hex EVM transfers accurately; validate <code>bytesN</code> precompile argument
            lengths; and preserve duplicate keys and ordering in <code>bittensor-core</code> batched
            storage queries.
          </p>
          <p>
            The TypeScript SDK (PRs #3496 and #3507) regenerates descriptors and catalogs against
            the spec-602 metadata, adds <code>redeem_basket</code> and{' '}
            <code>basket_redeem_preview</code> with <code>u64</code> bigint read dispatch, fixes
            browser WASM packaging and ESM-only <code>./browser</code> exports, accepts{' '}
            <code>0x</code>-hex in <code>decodeExtrinsic</code>, decodes metagraph/identity bytes as
            UTF-8, adds machine-readable <code>*_rao</code> fields with <code>toJSON</code>,
            snapshots read arguments synchronously without invoking accessor getters, and replaces
            hardcoded catalog counts with metadata-snapshot parity checks.
          </p>
          <p>Wallets should sign with runtime spec 602 and transaction version 3.</p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
