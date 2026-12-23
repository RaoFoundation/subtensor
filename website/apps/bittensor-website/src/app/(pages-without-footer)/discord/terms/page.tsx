import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import Link from 'next/link';
import {Suspense} from 'react';
import styles from '../../terms/page.module.css';

export const metadata: Metadata = {
  title: {absolute: 'Bittensor Discord Applications — Terms of Service'},
  description:
    'Terms of Service for the official Bittensor Discord applications operated by Rao Foundation.',
  alternates: {canonical: '/discord/terms'},
};

const Page = () => {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>Bittensor Discord Applications — Terms of Service</h1>
          <p className={styles.effective_date}>Effective Date: December 21, 2026</p>
        </section>

        <section className={styles.section}>
          <p>
            These Terms of Service govern your use of the official Bittensor Discord applications
            operated by Rao Foundation (&ldquo;we&rdquo;, &ldquo;us&rdquo;) in connection with the
            official Bittensor Discord server (
            <a
              href='https://discord.gg/qasY3HA9F9'
              target='_blank'
              rel='noopener noreferrer'
              className={styles.inline_link}
            >
              https://discord.gg/qasY3HA9F9
            </a>
            ):
          </p>
          <ul className={styles.list}>
            <li>
              <strong>RaoFoundation</strong> (Application ID 1575592378448871664) — server
              administration, anti-scam and moderation tooling, subnet channel lifecycle management
              and ranking, and subnet owner badge verification.
            </li>
            <li>
              <strong>Subtensor</strong> (Application ID 1489892116204224542) — on-chain
              hyperparameter, governance, and Subtensor repository notifications.
            </li>
            <li>
              <strong>Bittensor</strong> (Application ID 1584386983558520864) — community Q&amp;A
              assistant answering Bittensor questions in private threads and direct messages.
            </li>
          </ul>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>1. Acceptance of Terms</h2>
          <p>
            By interacting with any of these applications, you agree to these Terms and to
            Discord&apos;s Terms of Service (
            <a
              href='https://discord.com/terms'
              target='_blank'
              rel='noopener noreferrer'
              className={styles.inline_link}
            >
              https://discord.com/terms
            </a>
            ) and Community Guidelines (
            <a
              href='https://discord.com/guidelines'
              target='_blank'
              rel='noopener noreferrer'
              className={styles.inline_link}
            >
              https://discord.com/guidelines
            </a>
            ).
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>2. Permitted Use</h2>
          <p>
            These applications are provided for community administration, verification,
            notifications, and informational Q&amp;A in the official Bittensor Discord server. You
            may not abuse, spam, attempt to bypass rate limits or moderation controls, or use the
            applications for unlawful or harmful activity.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>3. Informational Q&amp;A Disclaimer</h2>
          <p>
            Responses from the Bittensor Q&amp;A application are generated automatically with an AI
            language model for informational purposes only. They may be incomplete or inaccurate and
            are not financial, legal, or investment advice.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>
            4. Bittensor Network Risk and No Responsibility for Loss of Funds
          </h2>
          <p>
            You use the Bittensor network, the Subtensor software, TAO, subnet alpha tokens,
            staking, lending and any related features entirely at your own risk. Rao Foundation
            takes no responsibility or liability for any loss of funds. See the{' '}
            <Link href='/terms' className={styles.inline_link}>
              Bittensor Terms of Service
            </Link>
            .
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>5. Moderation and Access</h2>
          <p>
            We may restrict, suspend, or revoke access to any application or modify or discontinue
            features at any time to protect the community or comply with Discord policies.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>6. No Warranty; Limitation of Liability</h2>
          <p>
            The applications are provided &ldquo;as is&rdquo; and &ldquo;as available&rdquo; without
            warranties of any kind. To the maximum extent permitted by law, Rao Foundation is not
            liable for indirect, incidental, or consequential damages arising from your use of these
            applications.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>7. Changes and Contact</h2>
          <p>
            We may update these Terms from time to time by posting a revised version at this URL.
            Questions can be directed to server administrators in the official Bittensor Discord
            server (
            <a
              href='https://discord.gg/qasY3HA9F9'
              target='_blank'
              rel='noopener noreferrer'
              className={styles.inline_link}
            >
              https://discord.gg/qasY3HA9F9
            </a>
            ).
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
};

export default Page;
