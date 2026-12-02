import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V498 Upgrade: Hotkey Swaps and Python SDK',
  description:
    'Runtime spec 498 hotkey-swap weight-commit cleanup and Python SDK 11.3.8 with btcli overview and RTL terminal fixes.',
  alternates: {canonical: '/releases/v498-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V498 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 498 · Python SDK 11.3.8
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V498 raises the runtime spec version from <strong>497</strong> to <strong>498</strong>.
            The transaction version stays at <strong>2</strong>. Relative to V497, this runtime
            release adds no calls, storage migrations, or parameter changes.
          </p>
          <p>
            Once the upgrade activates, refresh the runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before continuing approvals.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v497-upgrade'>
              V497 release notes
            </Link>{' '}
            for the sudo signing safeguards carried forward.
          </p>
        </section>
        <section className={styles.section} id='validator-hotkey-swaps'>
          <h2 className={styles.subtitle}>Recommit pending weights after a hotkey swap</h2>
          <p>
            Once V498 activates, a successful hotkey swap discards pending hash-based weight
            commitments signed by the old hotkey on each subnet affected by the swap. A
            subnet-scoped swap leaves commitments on other subnets intact. The swap also preserves
            commitments already signed by the replacement hotkey.
          </p>
          <p>
            For each affected subnet and mechanism where you still want to publish a pending update,
            submit a fresh commitment signed by the replacement hotkey. Reveal the weights during
            the new commitment’s reveal window. The old commitment cannot be revealed.
          </p>
        </section>
        <section className={styles.section} id='emission-weights-api'>
          <h2 className={styles.subtitle}>Emission weights runtime API</h2>
          <p>
            <code>SubnetInfoRuntimeApi</code> moves to version 4 with{' '}
            <code>get_subnet_emission_weights_v2</code>, which adds a subnet’s gamma shares to what{' '}
            <code>get_subnet_emission_weights</code> returns. The older method is still served and
            is now deprecated. The Python SDK reads the split through the new one, with the same
            result.
          </p>
        </section>
        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>Python SDK 11.3.8</h2>
          <p>
            This package release adds the top-level <code>btcli overview</code> command, which lists
            each registered UID’s stake, incentive, emission per tempo, dividends, validator permit,
            and last-update age across local and owned hotkeys at a single pinned block. It also
            fixes right-to-left subnet token symbol reordering in stake, conviction, and metagraph
            CLI views, preserves subnet 90’s Ogham symbol, and normalizes on-chain subnet names to
            single-line terminal text.
          </p>
          <p>
            After the stable packages are published, install <code>bittensor==11.3.8</code> for the
            CLI updates. <code>bittensor-core</code> 0.1.15 accompanies this release with no native
            code changes.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
