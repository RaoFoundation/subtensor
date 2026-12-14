import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V507 Upgrade',
  description: 'Runtime version 507, signing guidance and the Python SDK lending storage update.',
  alternates: {canonical: '/releases/v507-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V507 Upgrade</h1>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime compatibility</h2>
          <p>
            V507 raises <code>spec_version</code> from <strong>505</strong> to <strong>507</strong>.
            The <code>transaction_version</code> stays at <strong>3</strong>. This upgrade adds no
            runtime calls or storage migrations.
          </p>
          <p>
            After activation, refresh runtime metadata. If you prepared a transaction for an earlier
            spec version, rebuild the signing payload and sign it again before submitting it.
          </p>
        </section>

        <section className={styles.section} id='lending'>
          <h2 className={styles.subtitle}>Lending data in the Python SDK</h2>
          <p>
            The generated bindings now include <code>Lending.ShortCapPrincipalTotal</code>. This
            storage item reports the total opening principal, in RAO, that counts toward a subnet’s
            short open interest cap. It was already present in the{' '}
            <Link className={styles.inline_link} href='/releases/v505-upgrade'>
              V505 runtime
            </Link>
            .
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
