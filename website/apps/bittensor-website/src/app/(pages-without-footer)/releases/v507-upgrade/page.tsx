import type {Metadata} from 'next';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V507 Upgrade',
  description: 'Runtime 507 rejects empty childkey updates below the stake threshold when there is no relation to clear.',
  alternates: {canonical: '/releases/v507-upgrade'},
};

export default function Page() {
  return (
    <main className={styles.page_container}>
      <header className={styles.title_section}>
        <h1 className={styles.paper_title}>The V507 Upgrade</h1>
      </header>
      <section className={styles.section}>
        <p>
          Below the stake threshold, clearing childkeys requires an active or pending relation.
        </p>
        <p>Refresh runtime metadata and rebuild pending signing payloads after activation.</p>
      </section>
    </main>
  );
}
