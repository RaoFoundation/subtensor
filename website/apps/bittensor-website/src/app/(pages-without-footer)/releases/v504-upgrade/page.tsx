import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V504 Upgrade: Runtime and Python SDK',
  description: 'Runtime spec 504 and paired Python SDK 11.3.12 / bittensor-core 0.1.19.',
  alternates: {canonical: '/releases/v504-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V504 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 504 · Python SDK 11.3.12
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V504 raises the runtime <code>spec_version</code> from <strong>501</strong> to{' '}
            <strong>504</strong>. The <code>transaction_version</code> stays at <strong>3</strong>.
            Specs 502 and 503 are skipped: 502 is a private hotfix and 503 was never released.
            Relative to V501, this release adds no new runtime calls, storage migrations, or
            parameter changes.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v501-upgrade'>
              V501 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.12 and <code>bittensor-core</code> 0.1.19
          </h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.12</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.17</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.19</code> for the paired V504 release train, carrying forward the V501 SDK and
            native core surface.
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
