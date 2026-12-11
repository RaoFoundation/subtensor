import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V505 Upgrade: Runtime and Python SDK',
  description:
    'Runtime spec 505 ships lending short-cap and schedule fixes from lending-v2.3-shorts, with Python SDK 11.3.12 / bittensor-core 0.1.19.',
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
            Specs 503 and 504 are unused on this train.
          </p>
          <p>
            This release starts from the lending fixes merged from{' '}
            <code>lending-v2.3-shorts</code> (
            <Link className={styles.inline_link} href='https://github.com/RaoFoundation/subtensor/pull/3442'>
              PR #3442
            </Link>
            ). Contributors can target <code>release-505</code> with further changes before the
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
            for the lending pallet that this release builds on.
          </p>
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
