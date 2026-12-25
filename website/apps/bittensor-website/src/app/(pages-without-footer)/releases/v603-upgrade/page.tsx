import FadeInWrapper from '@/app/components/FadeInWrapper';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V603 Upgrade — Stake-gated off-chain account messaging',
  description:
    'Adds on-chain messaging space authority, ProxyType::Messaging delegation, MessagingRuntimeApi, opt-in node statement store, and Python/TypeScript SDK messaging support.',
  alternates: {canonical: '/releases/v603-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V603 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Stake-gated off-chain account messaging · Proposed
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Overview</h2>
          <p>
            V603 advances the runtime from spec 602 to spec 603 and adds stake-gated off-chain
            account messaging for Bittensor accounts, subnets, and clients.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>On-chain authority</h2>
          <p>
            <code>ProxyType::Messaging</code> lets an offline coldkey authorize a zero-delay
            delegate to sign statements and receive encrypted DMs without granting spend or stake
            permissions. <code>SubtensorModule::set_messaging_space</code> configures public space
            channels, posting rules (<code>Staked</code>, <code>MinStake</code>,{' '}
            <code>Neurons</code>, <code>Validators</code>, <code>Moderators</code>), and moderators
            for subnet spaces and the root-owned general space.
          </p>
          <p>
            <code>MessagingRuntimeApi</code> exposes <code>messaging_spaces</code>,{' '}
            <code>messaging_can_sign</code> (enforcing <code>pallet_pq_keys::is_ec_allowed</code>),{' '}
            <code>messaging_budget</code> (256 KiB per TAO staked above 0.1 TAO, 1 MiB neuron floor,
            capped at 64 MiB), and <code>messaging_can_post</code>.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Opt-in node statement store</h2>
          <p>
            <code>node-subtensor</code> adds an opt-in statement store enabled with{' '}
            <code>--enable-statement-store</code> (disabled by default so non-participating nodes
            are unaffected). Participating nodes gossip statements, reconcile gaps with Negentropy
            over active statement peers, enforce stake budgets and moderation uniformly, and expose{' '}
            <code>statement_submit</code>, <code>statement_read</code>,{' '}
            <code>statement_status</code>, and <code>statement_subscribe</code> over JSON-RPC.
          </p>
        </section>
        <section className={styles.section}>
          <h2 className={styles.subtitle}>Python and TypeScript SDKs</h2>
          <p>
            Python SDK 11.3.18 / bittensor-core 0.1.25 and the TypeScript SDK expose public spaces,
            encrypted DMs and private groups, replaceable private records, moderation, live
            subscriptions (including multiplexed TypeScript feeds), <code>set_messaging_space</code>,
            the <code>messaging_*</code> reads, and <code>btcli message</code>.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
