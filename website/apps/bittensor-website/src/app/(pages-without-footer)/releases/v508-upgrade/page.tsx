import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V508 Upgrade',
  description:
    'Runtime version 508 and Python SDK 11.3.14 / bittensor-core 0.1.21: force-settle lending shorts at end, utilisation-scaled short rates from measured staker-yield EMA, root-stake short collateral, pool liquidity tax (default off), unified TAO burn/recycle switch, ProxyType::Lending, and related migrations.',
  alternates: {canonical: '/releases/v508-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V508 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V508 raises <code>spec_version</code> from <strong>507</strong> to <strong>508</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v507-upgrade'>
              V507 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='lending-force-settle'>
          <h2 className={styles.subtitle}>Lending shorts: force settle at end</h2>
          <p>
            When a short reaches its end block and the full buy-back of its alpha cannot fill, the
            chain force-settles that short in the same block as a default: it charges interest, buys
            what proceeds and collateral can pay for, writes off or returns the rest, and removes
            the position. A short that can close in full at its end is unchanged (
            <code>ShortExpired</code>).
          </p>
          <p>
            There is no live overdue state and no rate-cap accrual after a failed end. Pre-v8
            overdue shorts still open at upgrade are rewritten in place (storage version 8 drops
            the <code>overdue</code> field). At a later scheduled charge whose end window has
            already ended, the chain first tries a normal full close; only if that close cannot
            fill does it force-settle as a default (same order as end-block expiry).
          </p>
        </section>

        <section className={styles.section} id='event-indexes'>
          <h2 className={styles.subtitle}>Lending event indexes (stable vs live 507)</h2>
          <p>
            <code>ShortOverdue {'{ who, netuid }'}</code> is kept at its live-spec-507 index
            (variant 8) as a deprecated, never-emitted placeholder so that{' '}
            <code>ShortSettledOnDissolution</code> and later variants keep their 507 indexes. New
            events are appended at the end. <code>ShortDefaulted</code> adds{' '}
            <code>residual_burned</code> (same variant index; field layout extended).
          </p>
        </section>

        <section className={styles.section} id='residual-alpha-burn'>
          <h2 className={styles.subtitle}>Minted residual burned from the alpha reserve</h2>
          <p>
            When a minted short (<code>ShortKind::Mint</code>) defaults or is force-settled at its
            end and the buy-back cannot take all of its alpha, the unbought residual is burned from{' '}
            <code>SubnetAlphaIn</code> with no TAO paid, down to the swap minimum that keeps the
            pool quoting. Only the unburnable remainder stays on <code>ResidualAlpha</code>.
            Lift-funded shorts and dissolution settlement do not take this burn path.{' '}
            <code>ShortDefaulted</code> reports <code>residual_burned</code>.
          </p>
        </section>

        <section className={styles.section} id='squeeze-burn'>
          <h2 className={styles.subtitle}>Chain closes and defaults: TAO above the open</h2>
          <p>
            Holder closes, chain ends that fill, defaults, and end-block force settles burn only
            the net TAO the pool kept from that short above what the open removed (
            <code>P</code> for minted, <code>L + P</code> for lift-funded). Buy-back swap fees leave
            for the block author and do not enter <code>SubnetTAO</code>, so they are not burned.
            This keeps the pool from ending above its pre-open TAO by leftover collateral.
          </p>
        </section>

        <section className={styles.section} id='root-stake-collateral'>
          <h2 className={styles.subtitle}>Short collateral from locked root stake</h2>
          <p>
            <code>open_short_with_root_stake</code> opens a short whose collateral is a lock on the
            caller&apos;s existing root stake (netuid 0) on a named hotkey. The stake stays staked
            and keeps earning root dividends; only the locked amount cannot be unstaked, moved,
            transferred, or swapped. Sale proceeds stay in lending custody. Interest and settlements
            draw from the locked stake inside the pallet. The free-TAO path (<code>open_short</code>
            ) is unchanged.
          </p>
          <p>
            Locked root-stake collateral counts against the coldkey&apos;s conviction transfer
            lock availability (same family of guards as miner collateral and other lending locks):
            a transfer or unstake that would leave the locked amount uncovered is refused.
          </p>
          <p>
            Before a root-stake draw (interest burn or materialisation into custody), the chain
            best-effort flushes pending basket deposits for that hotkey (same flush a normal root
            unstake uses, bounded by the existing basket flush row cap). If the flush does not
            complete, the draw still proceeds; the draw path never returns{' '}
            <code>BasketDepositPending</code>. Flush weight is included in the interest-charge /
            expiry hook weight.
          </p>
        </section>

        <section className={styles.section} id='short-interest'>
          <h2 className={styles.subtitle}>Utilisation-scaled short interest</h2>
          <p>
            Short interest on each subnet scales linearly with open-interest utilisation of that
            subnet&apos;s short cap. The short <strong>base</strong> is{' '}
            <code>min(y_measured, rate_cap_bps)</code> — there is <strong>no APR floor</strong>.{' '}
            <code>lending.apr_bps</code> remains in storage/API for compatibility but does not
            enter the short base. At empty books the rate is that base; at a full cap it is{' '}
            <code>rate_cap_bps</code>; in between it is the linear blend. Utilisation uses the same
            counted amount and share the open-interest cap check uses. The per-subnet debt index
            re-reads utilisation every block. Per-position stretch (debt above holdings) stays on
            top. Longs keep the previous APR / long-side yield floor model.
          </p>
        </section>

        <section className={styles.section} id='staker-yield-ema'>
          <h2 className={styles.subtitle}>Measured staker-yield EMA</h2>
          <p>
            Lending shorts read an EMA of measured alpha-staker yield (
            <code>SubnetStakerYieldEma</code>). Before any sample, readers fall back to a seed of{' '}
            <code>2 × root_proportion</code> (default short-side multiplier). Each epoch sample
            annualises with actual blocks since the previous mechanism step (
            <code>now − LastMechansimStepBlock</code>, tempo only as a first-epoch fallback), not
            the configured tempo alone. The EMA uses exact half-life weight{' '}
            <code>a = 1 − 2^(−elapsed/H)</code> with default <code>H = 50_400</code> blocks (7 days
            at 12 s). Storage keeps nano-bps (whole bps × 10⁹) so small upward steps are not
            truncated away; public reads still return whole bps.
          </p>
          <p>
            Root sets the half-life with <code>AdminUtils::sudo_set_staker_yield_half_life_blocks</code>{' '}
            (<code>call_index</code> 141). Pre-start subnets (no <code>FirstEmissionBlockNumber</code>
            ) do not write EMA samples, so they keep the seed. On subnet dissolution,{' '}
            <code>SubnetStakerYieldEma</code> and <code>SubnetStakerYieldStakePeak</code> are
            cleared with the other per-subnet maps.
          </p>
        </section>

        <section className={styles.section} id='pool-liquidity-tax'>
          <h2 className={styles.subtitle}>Pool liquidity tax</h2>
          <p>
            Each block, every non-root subnet can burn the same fraction of both{' '}
            <code>SubnetTAO</code> and <code>SubnetAlphaIn</code>, so the pool price does not
            change. The annual rate is <code>PoolLiquidityTaxBps</code>: default <strong>0</strong>{' '}
            (off). Root enables or changes it with{' '}
            <code>AdminUtils::sudo_set_pool_liquidity_tax_bps</code> (<code>call_index</code> 140);
            the maximum is <strong>5_000</strong> bps (50%/yr). TAO removal goes through the
            global recycle/burn switch. Reserves never fall below the swap minimum floor. Root
            (netuid 0) is untouched.
          </p>
        </section>

        <section className={styles.section} id='tao-removal'>
          <h2 className={styles.subtitle}>Unified TAO recycle / burn switch</h2>
          <p>
            Every site that removes TAO through <code>recycle_or_burn_tao</code> /{' '}
            <code>recycle_or_burn_credit</code> (fees, dust, swaps, lending custody, pool-tax TAO,
            root registration, leftover emission, and related paths) follows a single global mode:
          </p>
          <ul>
            <li>
              <code>RemovalMode</code> (<code>TaoRemovalMode</code>): default{' '}
              <strong>Burn</strong> — Balances issuance falls; Subtensor <code>TotalIssuance</code>{' '}
              does not. <strong>Recycle</strong> — both fall (legacy re-mintable behaviour).
            </li>
            <li>
              Root sets the mode with <code>AdminUtils::sudo_set_tao_removal_mode</code> (
              <code>call_index</code> 142).
            </li>
            <li>
              Counters: <code>TotalTaoBurned</code>, <code>TotalTaoRecycled</code>,{' '}
              <code>TaoBurnedThisBlock</code>, <code>TaoRecycledThisBlock</code>, plus last-block
              mirrors rolled at block start. Totals and per-block counters start at{' '}
              <strong>0</strong> at upgrade (no historical backfill).{' '}
              <code>IssuanceAccountingGap</code> freezes the Balances ↔ Subtensor gap so{' '}
              <code>TotalIssuance == Balances::total_issuance + TotalTaoBurned + IssuanceAccountingGap</code>
              .
            </li>
            <li>
              Runtime API <code>TaoRemovalRuntimeApi::get_tao_removal_mode</code> returns{' '}
              <code>0</code> for Burn and <code>1</code> for Recycle.
            </li>
          </ul>
        </section>

        <section className={styles.section} id='lending-proxy'>
          <h2 className={styles.subtitle}>
            <code>ProxyType::Lending</code>
          </h2>
          <p>
            V508 adds <code>ProxyType::Lending</code> (index 23). That narrow proxy admits only the
            seven position open/close calls (<code>open_short</code>,{' '}
            <code>open_short_with_root_stake</code>, <code>close_short</code>,{' '}
            <code>open_long</code>, <code>close_long</code>, <code>open_buy_long</code>,{' '}
            <code>close_buy_long</code>). It never reaches lending root admin. Broad proxies such as{' '}
            <code>NonTransfer</code>, <code>NonCritical</code>, and <code>NonFungible</code> still
            deny lending calls; only <code>Any</code> and <code>Lending</code> cover the grant. The
            EVM proxy precompile accepts the same index through the existing <code>uint8</code>{' '}
            mapping.
          </p>
        </section>

        <section className={styles.section} id='migrations'>
          <h2 className={styles.subtitle}>Migrations on upgrade</h2>
          <p>Among the migrations that run when moving onto 508:</p>
          <ul>
            <li>
              <strong>Lending storage version 8</strong> — drops the <code>overdue</code> field on
              positions; rewrites layout; related lending one-shots (lift totals, cap principal,
              schedule tickets, settle averages) as implemented in{' '}
              <code>pallet_lending</code> migrations.
            </li>
            <li>
              <code>resync_basket_sell_cap_v3</code> — resyncs per-fund and per-subnet basket live
              alpha to escrow + pending (runtime <code>Migrations</code> tuple).
            </li>
            <li>
              <code>reconcile_alpha_accounting</code> — one-shot reconciliation of{' '}
              <code>SubnetAlphaOut</code> against live alpha claims plus <code>AlphaBurned</code>{' '}
              (runtime <code>Migrations</code> tuple).
            </li>
            <li>
              <code>migrate_tao_removal_accounting</code> — freezes{' '}
              <code>IssuanceAccountingGap</code>, sets <code>RemovalMode</code> to Burn, zeroes burn
              / recycle totals and per-block counters (pallet <code>on_runtime_upgrade</code>).
            </li>
            <li>
              <code>migrate_staker_yield_ema_precision</code> — rewrites any whole-bps{' '}
              <code>SubnetStakerYieldBps</code> rows into nano-bps <code>SubnetStakerYieldEma</code>{' '}
              (pallet <code>on_runtime_upgrade</code>).
            </li>
          </ul>
          <p>
            Earlier one-shot migrations already in the runtime tuple (for example basket sell-cap
            seeds v1/v2, subnet state) remain; they no-op when their <code>HasMigrationRun</code>{' '}
            stamp is set.
          </p>
        </section>

        <section className={styles.section} id='also-merged'>
          <h2 className={styles.subtitle}>Also included in this release tree</h2>
          <ul>
            <li>
              <strong>#3492</strong> — Basket sell-cap live alpha kept in step with fund holdings
              (resync / accounting drift fix).
            </li>
            <li>
              <strong>#3490</strong> — Alpha conservation to exact rao and{' '}
              <code>SubnetAlphaOut</code> reconciliation.
            </li>
            <li>
              <strong>#3491</strong> — Universal limit-order format.
            </li>
            <li>
              <strong>#3487</strong> — Offline ML-DSA preparation pins nonce and mortal era through
              to the signed extrinsic.
            </li>
            <li>
              <strong>#2853</strong> — TypeScript / browser SDK alongside the Rust core policy
              surface.
            </li>
            <li>
              <strong>#3458</strong> — Runtime performance: swap U256 Q96 math, shared block-step
              subnet lists, fused lending <code>on_initialize</code> walks, Yuma sparse bonds /
              stakes, and related extrinsic / share-pool trims.
            </li>
          </ul>
        </section>

        <section className={styles.section} id='sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.14, <code>bittensor-core</code> 0.1.21, and TypeScript SDK
          </h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.14</code> and{' '}
            <code>bittensor-core</code> to <code>0.1.21</code> for the paired V508 release.
            Generated call tables include <code>Lending.open_short_with_root_stake</code>. The
            Python intent uses <code>hotkey_ss58</code> (so CLI address-book /{' '}
            <code>*_ss58</code> resolvers apply) and reports netuids <code>0</code> (root) plus the
            short&apos;s <code>netuid</code>. Policy catalogs list the new op under{' '}
            <code>ProxyType::Lending</code> / trusted leaves with unbounded spend metadata like
            other root-stake opens. TypeScript descriptors, error catalog, intent catalog, intents,
            and lending reads target spec 508; short reads no longer expose an <code>overdue</code>{' '}
            field. Refresh metadata-derived fixtures after activation.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
