import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V499 Upgrade: Yuma Emission Reporting and SDK Key Hardening',
  description:
    'V499 fixes double-weighted stored Emission aggregation on multi-mechanism Yuma subnets ' +
    'without changing payouts, and ships Python SDK 11.3.9 / bittensor-core 0.1.16 with ' +
    'Ed25519 signing key zeroization and secret-free key derivation errors.',
  alternates: {canonical: '/releases/v499-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V499 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Yuma emission reporting · SDK key hardening · Runtime spec 499 · Python SDK 11.3.9
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Runtime changes</h2>
          <p>
            V499 raises the runtime spec version from <strong>498</strong> to <strong>499</strong>.
            The transaction version stays at <strong>2</strong>. V499 adds no new runtime calls,
            storage migrations, or parameter changes.
          </p>
          <p>
            On multi-mechanism Yuma subnets, subnet-level stored <code>Emission</code> now sums
            per-mechanism emission directly instead of weighting by each mechanism&apos;s budget
            share a second time, matching the Null consensus path. Each mechanism&apos;s epoch
            already scales a UID&apos;s emission by its share of the subnet budget, so the extra
            weighting previously under-reported stored <code>Emission</code> (for example, a 75/25
            split stored 62.5% of paid emissions and ranked miners on the smaller mechanism too
            low).
          </p>
          <p>
            Server and validator payouts are unchanged. Starting from each subnet&apos;s next epoch
            after activation, wallets, indexers, and SDK consumers may observe higher reported{' '}
            <code>Emission</code> values on multi-mechanism subnets, and registration replacement
            and UID trimming rank UIDs in line with paid emissions again.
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
          <h2 className={styles.subtitle}>Python SDK 11.3.9 and bittensor-core 0.1.16</h2>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.9</code> and <code>bittensor-core</code> to{' '}
            <code>0.1.16</code> for the paired V499 release train with two key-handling security
            fixes in <code>bittensor-core</code>:
          </p>
          <p>
            <strong>Zeroize Ed25519 signing keys on drop:</strong> Ed25519 <code>Keypair</code>{' '}
            instances now store their signing key in{' '}
            <code>Zeroizing&lt;ed25519_zebra::SigningKey&gt;</code> (matching hashed-account keys),
            so dropping a keypair erases its seed, expanded scalar, and nonce prefix. Mnemonic and
            secret-URI construction derive the seed directly with zeroizing buffers rather than
            creating a temporary <code>sp_core::ed25519::Pair</code>.
          </p>
          <p>
            <strong>Strip secret input from key derivation and keyfile errors:</strong> Key
            constructors taking secret input (secret URIs, mnemonics, seeds, private keys, encrypted
            JSON, and keyfile <code>secretSeed</code> hex) drop underlying dependency errors and
            return fixed messages under the same error categories so malformed phrases, passwords,
            or seed characters are never echoed in error strings.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
