import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V505 Upgrade: Runtime and Python SDK',
  description:
    'Runtime spec 505 merges release-503 with lending-v2.3-shorts fixes, paired with Python SDK 11.3.12 / bittensor-core 0.1.19.',
  alternates: {canonical: '/releases/v505-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V505 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 505 · Python SDK 11.3.12
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V505 raises the runtime <code>spec_version</code> from <strong>502</strong> to{' '}
            <strong>505</strong>. The <code>transaction_version</code> stays at <strong>3</strong>.
            Specs 503 and 504 are not used as separate mainnet ships on this train: their content
            lands in V505.
          </p>
          <p>
            This staging branch merges{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3434'
            >
              release-503 (PR #3434)
            </Link>
            , the lending fixes from{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3442'
            >
              lending-v2.3-shorts (PR #3442)
            </Link>
            , and follow-ups{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3432'
            >
              #3432
            </Link>
            ,{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3433'
            >
              #3433
            </Link>
            ,{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3438'
            >
              #3438
            </Link>
            ,{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3439'
            >
              #3439
            </Link>
            , and{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/pull/3440'
            >
              #3440
            </Link>
            . Contributors can target <code>release-505</code> with further changes before the
            mainnet push. The notes below will grow as more pull requests land.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v502-upgrade'>
              V502 release notes
            </Link>{' '}
            for the hardening release this train follows, and the{' '}
            <Link className={styles.inline_link} href='/releases/v503-upgrade'>
              V503 notes
            </Link>{' '}
            for the Lending guide that V505 carries forward.
          </p>
        </section>

        <section className={styles.section} id='from-release-503'>
          <h2 className={styles.subtitle}>From release-503</h2>
          <ul className={styles.list}>
            <li>
              The Lending pallet for shorts, longs and buying longs on subnet alpha, each switched
              off until root turns it on. See the{' '}
              <Link className={styles.inline_link} href='/releases/v503-upgrade/lending'>
                Lending guide
              </Link>
              .
            </li>
            <li>
              Proxied MEV Shield carriers: a proxy delegate can submit a shielded transaction for
              its real account (
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3419'
              >
                PR #3419
              </Link>
              ).
            </li>
            <li>
              <code>RealPaysFee</code>: a delegate that has never held TAO can transact when its
              real account pays the fee (
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3422'
              >
                PR #3422
              </Link>
              ).
            </li>
            <li>Paired Python SDK 11.3.12 / bittensor-core 0.1.19 (btcli lending, shield carriers).</li>
          </ul>
        </section>

        <section className={styles.section} id='follow-ups'>
          <h2 className={styles.subtitle}>Follow-ups merged into release-505</h2>
          <ul className={styles.list}>
            <li>
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3432'
              >
                PR #3432
              </Link>
              : pin accepted runtime WebAssembly rules.
            </li>
            <li>
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3433'
              >
                PR #3433
              </Link>
              : include deferred dividends in basket claim preview.
            </li>
            <li>
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3438'
              >
                PR #3438
              </Link>
              : btcli fund-safety and wallet prompt fixes.
            </li>
            <li>
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3439'
              >
                PR #3439
              </Link>
              : shielded mortality / CRv3 epoch schedule matching.
            </li>
            <li>
              <Link
                className={styles.inline_link}
                href='https://github.com/RaoFoundation/subtensor/pull/3440'
              >
                PR #3440
              </Link>
              : SDK policy keystore and wrapper call limits.
            </li>
          </ul>
        </section>


        <section className={styles.section} id='karl-settlement'>
          <h2 className={styles.subtitle}>Karl dereg settlement and excess burns (PR #3444)</h2>
          <ul className={styles.list}>
            <li>
              Excess TAO restored above the open&apos;s removed amount is burned on every short
              settlement path (expiry, voluntary close, default, and deregistration), not only
              the chain&apos;s end window.
            </li>
            <li>
              Long and buying-long deregistration simulates an AMM repayment against the frozen
              settlement snapshot so walk-away equity matches closing just before removal.
            </li>
            <li>
              Matching excess-alpha burns keep protocol-owned alpha from returning above what was
              lifted.
            </li>
          </ul>
        </section>

        <section className={styles.section} id='lending-fixes'>
          <h2 className={styles.subtitle}>Lending fixes from PR #3442</h2>
          <ul className={styles.list}>
            <li>
              The short open-interest cap counts each short&apos;s lifted TAO <code>L</code> plus
              sale proceeds <code>P</code>. New book <code>ShortLiftTotal</code>; storage version 4
              backfills it from open shorts at upgrade.
            </li>
            <li>
              A close does not free its counted room until the next block (
              <code>ShortClosedCountedThisBlock</code>).
            </li>
            <li>
              Short cover at open uses <code>max(start-of-block spot, ShortSlowPrice)</code>{' '}
              (half-life 25 blocks).
            </li>
            <li>
              Schedule tickets mix in the previous block hash, so remove and contains look up the
              stored ticket instead of recomputing it.
            </li>
          </ul>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.12 and <code>bittensor-core</code> 0.1.19
          </h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.12</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.17</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.19</code> for the paired V505 release train.
          </p>
          <Code
            language='bash'
            code={`# Install SDK 11.3.12 (pulls bittensor-core >= 0.1.17)
uv pip install "bittensor==11.3.12"
btcli --version`}
          />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
