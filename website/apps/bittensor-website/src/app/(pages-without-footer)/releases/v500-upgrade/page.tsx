import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V500 Upgrade: Runtime and Python SDK',
  description: 'Runtime spec 500 and paired Python SDK 11.3.10 / bittensor-core 0.1.17.',
  alternates: {canonical: '/releases/v500-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V500 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 500 · Python SDK 11.3.10
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes</h2>
          <p>
            V500 raises the runtime <code>spec_version</code> from <strong>499</strong> to{' '}
            <strong>500</strong>. The <code>transaction_version</code> goes from <strong>2</strong>{' '}
            to <strong>3</strong>. The signed coldkey swap uses call index <strong>200</strong>.
            Index <strong>71</strong> is reserved for compatibility with older stored calls.
          </p>
          <p>
            Once the upgrade activates, refresh runtime metadata and rebuild signing payloads
            prepared under earlier versions. Regenerate and review any pending root parameter
            proposals before approving.
          </p>
          <p>
            See the{' '}
            <Link className={styles.inline_link} href='/releases/v499-upgrade'>
              V499 release notes
            </Link>{' '}
            for the prior release.
          </p>
        </section>

        <section className={styles.section} id='coldkey-swap'>
          <h2 className={styles.subtitle}>Coldkey swaps and recovery</h2>
          <p>
            A new coldkey swap executes immediately. The five-day announcement delay and dispute
            window apply only to swaps announced before V500. A holder of the coldkey or its
            zero-delay Any proxy can move the account’s transferable assets and ownership in one
            call. Review the destination and the controller’s proxy grants before swapping.
          </p>
          <p>
            For an account that needs a review period, <code>btcli proxy protect</code> creates a
            pure proxy controlled by a delayed Any grant. Keep zero-delay Any grants out of that
            account’s proxy configuration.
          </p>
          <p>
            New swaps reserve an inclusion fee based on the maximum swap weight. If the swapping
            coldkey paid the fee, the unused part goes to the destination after a successful swap.
            The separate key swap charge is 0.1 TAO.
          </p>
          <p>
            Use <code>btcli wallet swap-check</code> to check an existing announcement or recovery
            lock. For a locked account, governance can fully reset the lock or authorize a direct{' '}
            <code>Sudo.sudo_as</code> swap from the affected coldkey. The source needs the key swap
            cost plus the existential deposit in free TAO. Fund it separately if needed, submit the
            swap as the direct inner call, and check <code>SudoAsDone</code> and{' '}
            <code>ColdkeySwapped</code> for success.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.10 and <code>bittensor-core</code> 0.1.17
          </h2>
          <p>
            Raw call previews may show text beginning with <code>0x</code> as hex so multisig
            co-signers can reproduce the original call bytes. Identity views decode text for
            display.
          </p>
          <p>
            Bumps <code>bittensor</code> to <code>11.3.10</code> (requiring{' '}
            <code>bittensor-core&gt;=0.1.17</code>) and <code>bittensor-core</code> to{' '}
            <code>0.1.17</code> for the paired V500 release train.
          </p>
          <p>
            Publish and install the paired SDK after V500 is active on the target network. Use the
            previous SDK for coldkey announcements before activation. On V500, use the paired SDK
            for new swaps and for <code>btcli proxy protect</code>.
          </p>
          <Code
            language='bash'
            code={`# Install SDK 11.3.10 (pulls bittensor-core >= 0.1.17)
uv pip install "bittensor==11.3.10"
btcli --version`}
          />
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
