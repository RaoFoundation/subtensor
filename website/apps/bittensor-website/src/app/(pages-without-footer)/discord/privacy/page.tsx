import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../../terms/page.module.css';

export const metadata: Metadata = {
  title: {absolute: 'Bittensor Discord Applications — Privacy Policy'},
  description:
    'Privacy Policy explaining how Rao Foundation handles data processed by the official Bittensor Discord applications.',
  alternates: {canonical: '/discord/privacy'},
};

const Page = () => {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>Bittensor Discord Applications — Privacy Policy</h1>
          <p className={styles.effective_date}>Effective Date: December 21, 2026</p>
        </section>

        <section className={styles.section}>
          <p>
            This Privacy Policy explains how Rao Foundation (&ldquo;we&rdquo;, &ldquo;us&rdquo;)
            handles data processed by the official Bittensor Discord applications: RaoFoundation
            (1575592378448871664), Subtensor (1489892116204224542), and Bittensor
            (1584386983558520864).
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>1. What Data We Process and Store</h2>
          <ul className={styles.list}>
            <li>
              <strong>RaoFoundation (1575592378448871664):</strong> Uses Discord&apos;s Server
              Members and Message Content intents (Presence intent is disabled) only as needed for
              server administration, anti-scam moderation, subnet channel lifecycle management, and
              subnet owner verification. Stored operational records consist of: (a) Discord user ID
              to Bittensor coldkey mappings for active subnet owner badge claims; (b) subnet channel
              IDs, subnet owner Discord user IDs, and subnet member Discord user IDs for channel
              lifecycle management; (c) channel IDs for subnet ranking (no user data); and (d)
              moderation action logs (user_id, message_id, reason) and whitelist IDs. General server
              message content is not stored.
            </li>
            <li>
              <strong>Bittensor (1584386983558520864):</strong> Processes questions you send in
              direct messages or public channels to answer Bittensor questions in DMs or private
              threads. Stored operational records consist of: (a) your Discord user ID and the most
              recent 8 turns of DM messages and bot replies for conversation context; (b) rate-limit
              timestamps (user_id and timestamp) for DM and public usage; and (c) private Q&amp;A
              thread ID to Discord user ID mappings for multi-turn follow-ups. Public channel
              message content is not stored in our database.
            </li>
            <li>
              <strong>Subtensor (1489892116204224542):</strong> Stores GitHub pull request numbers
              only and does not collect or store Discord user data or message content.
            </li>
          </ul>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>2. How We Use Data</h2>
          <p>
            We use this data solely to operate moderation, subnet verification and channel
            management, on-chain/repository notifications, and community Q&amp;A in the official
            Bittensor Discord server. We do not sell your data or share it for advertising or
            marketing.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>3. Third-Party Processing</h2>
          <p>
            Questions submitted to the Bittensor Q&amp;A application are sent transiently to a
            third-party LLM inference provider solely to generate replies.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>4. Storage and Security</h2>
          <p>
            Operational databases are hosted on dedicated AWS infrastructure with encrypted EBS
            storage (AWS KMS).
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>5. Retention</h2>
          <ul className={styles.list}>
            <li>
              Public Q&amp;A rate-limit records are automatically deleted after 24 hours; DM
              rate-limit records are automatically deleted after 2 days.
            </li>
            <li>Deregistered subnet channels are archived after 7 days.</li>
            <li>DM conversation history is capped at the most recent 8 turns per user.</li>
            <li>
              Active subnet owner badge claims, subnet lifecycle records, moderation logs, and
              private Q&amp;A thread mappings are retained while operationally needed or until
              deleted upon request.
            </li>
          </ul>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>6. Data Deletion and Contact</h2>
          <p>
            You may request deletion of your stored records or ask privacy questions by contacting
            server administrators in the official Bittensor Discord server (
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

        <section className={styles.section}>
          <h2 className={styles.subtitle}>7. Updates</h2>
          <p>We may update this Privacy Policy by posting a revised version at this URL.</p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
};

export default Page;
