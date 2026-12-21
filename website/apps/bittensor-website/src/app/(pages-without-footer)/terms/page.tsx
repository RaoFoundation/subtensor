import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import Link from 'next/link';
import {Suspense} from 'react';
import styles from './page.module.css';

export const metadata: Metadata = {
  title: {absolute: 'Bittensor — Terms of Service'},
  description:
    'General Terms of Service for bittensor.com and the Bittensor network, operated by Rao Foundation.',
  alternates: {canonical: '/terms'},
};

const Page = () => {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>Terms of Service</h1>
          <p className={styles.effective_date}>Effective Date: December 21, 2026</p>
        </section>

        <section className={styles.section}>
          <p>
            These Terms of Service (&ldquo;Terms&rdquo;) govern your access to and use of{' '}
            <strong>bittensor.com</strong>, its documentation, and related informational resources
            published by <strong>Rao Foundation</strong> (&ldquo;we&rdquo;, &ldquo;us&rdquo;), as
            well as your interaction with the Bittensor protocol and open-source software. By
            accessing this website or using any Bittensor or Subtensor software, you acknowledge and
            agree to these Terms.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>1. Decentralized Protocol; No Custody or Control</h2>
          <p>
            Bittensor is a decentralized, open-source blockchain network (Subtensor) operated by
            independent validators, miners, subnet owners, developers, and participants worldwide.
            Rao Foundation does not control the Bittensor blockchain or any subnet, does not custody
            user funds or private keys, does not operate a financial exchange, broker, dealer, or
            intermediary, and cannot reverse, modify, cancel, or recover on-chain transactions.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>2. Use at Your Own Risk</h2>
          <p>
            You access and use the Bittensor network, Subtensor software, bittensor.com,
            documentation, SDKs, CLI tools, wallets, staking, subnet alpha tokens, lending and
            borrowing, shorting, governance, and any related tools or protocol features entirely at
            your own risk. Blockchain networks and decentralized protocols involve substantial
            technical, operational, and economic risks, including the risk of total loss of assets.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>3. No Responsibility for Loss of Funds</h2>
          <p>
            Rao Foundation assumes no responsibility or liability whatsoever for any loss of TAO,
            subnet alpha tokens, digital assets, or funds of any kind. Without limitation, Rao
            Foundation is not responsible for losses resulting from:
          </p>
          <ul className={styles.list}>
            <li>
              Protocol, runtime, pallet, smart contract, SDK, CLI, or other software bugs, defects,
              vulnerabilities, or runtime upgrades;
            </li>
            <li>
              Market volatility, price movements, slippage, liquidations, impermanent loss, or
              lending, borrowing, and shorting mechanics;
            </li>
            <li>
              Subnet deregistration, dissolution, emission changes, or validator slashing,
              underperformance, or downtime;
            </li>
            <li>
              Lost, forgotten, or compromised private keys, coldkeys, hotkeys, mnemonics, or seed
              phrases; or
            </li>
            <li>
              Phishing, scams, social engineering, unauthorized access, or failures of third-party
              wallets, interfaces, exchanges, or services.
            </li>
          </ul>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>4. No Financial, Legal, or Tax Advice</h2>
          <p>
            Nothing on bittensor.com, in our documentation, in our open-source repositories, or in
            official community channels constitutes financial, investment, trading, legal, or tax
            advice, nor a solicitation or recommendation to buy, sell, stake, lend, borrow, or hold
            any digital asset. You should consult qualified independent advisors before making any
            financial, legal, or tax decisions.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>5. No Warranty; Limitation of Liability</h2>
          <p>
            This website, its documentation, and all associated software and tools are provided
            &ldquo;AS IS&rdquo; and &ldquo;AS AVAILABLE&rdquo; without warranties of any kind,
            whether express, implied, or statutory, including without limitation implied warranties
            of merchantability, fitness for a particular purpose, title, and non-infringement. We do
            not warrant that the website, documentation, or protocol software will be uninterrupted,
            error-free, secure, or free of defects.
          </p>
          <p>
            To the fullest extent permitted by applicable law, Rao Foundation and its contributors
            shall not be liable for any direct, indirect, incidental, special, consequential,
            punitive, or exemplary damages, including without limitation loss of funds, digital
            assets, profits, revenue, goodwill, or data, arising out of or relating to your use of
            or inability to use the Bittensor network, Subtensor software, bittensor.com, or any
            related tools, even if advised of the possibility of such damages.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>6. Assumption of Risk and Compliance</h2>
          <p>
            You are solely responsible for understanding how the Bittensor protocol and any tools
            you interact with function, safeguarding your own keys and credentials, and complying
            with all laws, regulations, sanctions, and tax obligations applicable in your
            jurisdiction.
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>7. Related Policies</h2>
          <p>
            Use of the official Bittensor Discord applications is additionally governed by the{' '}
            <Link href='/discord/terms' className={styles.inline_link}>
              Bittensor Discord Applications — Terms of Service
            </Link>{' '}
            and the{' '}
            <Link href='/discord/privacy' className={styles.inline_link}>
              Bittensor Discord Applications — Privacy Policy
            </Link>
            .
          </p>
        </section>

        <section className={styles.section}>
          <h2 className={styles.subtitle}>8. Changes and Contact</h2>
          <p>
            We may update these Terms from time to time by posting a revised version at this URL.
            Your continued access or use after changes are posted constitutes acceptance of the
            revised Terms. Questions may be directed to server administrators in the official
            Bittensor Discord server (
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
