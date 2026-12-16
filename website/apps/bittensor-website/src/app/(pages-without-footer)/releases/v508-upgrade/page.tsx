import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V508 Upgrade',
  description:
    'Runtime version 508 and Python SDK 11.3.14 / bittensor-core 0.1.21: force-settle lending shorts at end, burn minted residual from SubnetAlphaIn, root-stake short collateral, pool liquidity tax, utilisation-scaled short interest, and ProxyType::Lending.',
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

        <section className={styles.section} id='lending'>
          <h2 className={styles.subtitle}>Lending shorts: force settle at end</h2>
          <p>
            When a short reaches its end block and the full buy-back of its alpha cannot fill, the
            chain force-settles that short in the same block as a default: it charges interest, buys
            what proceeds and collateral can pay for, writes off or returns the rest, and removes
            the position. There is no overdue state, no rate-cap accrual after a failed end, and no{' '}
            <code>ShortOverdue</code> event. A short that can close in full at its end is unchanged.
          </p>
          <p>
            Storage version 8 drops the <code>overdue</code> field on stored shorts. A short that was
            overdue at upgrade is rewritten in place and force-settled at its next scheduled interest
            charge.
          </p>
        </section>

        <section className={styles.section} id='residual-alpha-burn'>
          <h2 className={styles.subtitle}>Minted residual burned from the alpha reserve</h2>
          <p>
            When a minted short defaults or is force-settled at its end and the buy-back cannot take
            all of its alpha, the unbought residual is burned from <code>SubnetAlphaIn</code> with
            no TAO paid, so supply matches a full buy-back. The burn never drops the reserve below
            the swap minimum that keeps the pool quoting; only the unburnable remainder stays on{' '}
            <code>ResidualAlpha</code>. Lift-funded shorts and dissolution settlement are unchanged.{' '}
            <code>ShortDefaulted</code> reports <code>residual_burned</code>.
          </p>
        </section>

        <section className={styles.section} id='root-stake-collateral'>
          <h2 className={styles.subtitle}>Short collateral from locked root stake</h2>
          <p>
            A short can take its collateral as a lock on the caller&apos;s existing root stake
            (netuid 0) via <code>open_short_with_root_stake</code>. The stake stays on the chosen
            hotkey and keeps earning root dividends; only the locked amount is unavailable to
            unstake, move, transfer, or swap. Sale proceeds stay in lending custody and earn
            nothing. Interest and settlements draw from the locked stake inside the pallet. The
            free-TAO path (<code>open_short</code>) is unchanged;{' '}
            <code>transaction_version</code> stays at 3.
          </p>
        </section>

        <section className={styles.section} id='pool-liquidity-tax'>
          <h2 className={styles.subtitle}>Pool liquidity tax</h2>
          <p>
            Each block, every non-root subnet burns the same fraction of both{' '}
            <code>SubnetTAO</code> and <code>SubnetAlphaIn</code>, so the pool price does not
            change. The fraction compounds to 18%/yr by default (root-settable via{' '}
            <code>sudo_set_pool_liquidity_tax_bps</code>). Both sides leave issuance; nothing is
            paid to anyone. Reserves never fall below the swap minimum floor. Root (netuid 0) is
            untouched.
          </p>
        </section>

        <section className={styles.section} id='short-interest-utilisation'>
          <h2 className={styles.subtitle}>Utilisation-scaled short interest</h2>
          <p>
            Short interest on each subnet scales linearly with how much of that subnet&apos;s short
            open-interest cap is in use. At empty books the rate is the existing floor (
            <code>min(max(apr, y_short), rate_cap)</code>). At a full cap it is{' '}
            <code>rate_cap_bps</code> (200% at launch). In between it is the linear blend. The same
            counted amount and share the open-interest cap check uses define utilisation, so the
            rate reaches the cap exactly when no more shorts can open. There is no kink and no new
            parameter. The per-subnet debt index re-reads utilisation every block, so every open
            short of that subnet pays the higher rate when utilisation rises. The existing
            per-position stretch (debt above holdings) stays on top. Longs are unchanged.
          </p>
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

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.14 and <code>bittensor-core</code> 0.1.21
          </h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.14</code> and{' '}
            <code>bittensor-core</code> to <code>0.1.21</code> for the paired V508 release (after
            Release 507&apos;s 11.3.13 / 0.1.20). Short-position reads and the lending CLI no longer
            describe an overdue state. <code>Lending</code> is added to the proxy-type lists.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
