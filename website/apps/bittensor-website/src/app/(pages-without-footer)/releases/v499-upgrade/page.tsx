import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V499 Upgrade: Runtime and Python SDK',
  description: 'Runtime spec 499 and paired Python SDK 11.3.9 / bittensor-core 0.1.16.',
  alternates: {canonical: '/releases/v499-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V499 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 499 · Python SDK 11.3.9
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V499 raises the runtime spec version from <strong>498</strong> to <strong>499</strong>.
            The transaction version stays at <strong>2</strong>. Relative to V498, this branch has
            no new calls, storage migrations, or parameter changes yet.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v498-upgrade'>
              V498 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>Python SDK 11.3.9</h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.9</code> and <code>bittensor-core</code> to{' '}
            <code>0.1.16</code> for the paired V499 release train.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
