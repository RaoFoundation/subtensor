import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V498 Upgrade: Gamma Balances, Hotkey Swaps and Python SDK',
  description:
    'Runtime spec 498 gamma balances and transfers, hotkey-swap weight-commit cleanup, and Python SDK 11.3.8 with btcli overview and RTL terminal fixes.',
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
            V498 lets a coldkey hold gamma outside a deposit and send it to other coldkeys. Gamma
            sent to a coldkey lands in its gamma balance on the subnet unless the sender names a
            destination hotkey; no key can spend a balance until it is moved into a deposit, and
            gamma sent into a deposit is spent by its hotkey within the deposit&apos;s daily spend
            cap. <code>deposit_gamma</code> and <code>withdraw_gamma</code> move gamma between a
            balance and a deposit, and <code>transfer_gamma</code> sends an exact amount from a
            balance or deposit to another coldkey&apos;s balance or deposit.{' '}
            <code>deposit_gamma</code> can name the daily spend cap of a deposit it opens, as{' '}
            <code>mint_gamma</code> does. Another coldkey can open a deposit for a coldkey only at a
            hotkey no other coldkey owns, and only while it holds fewer than 32 across subnets and
            has no coldkey swap underway. A <code>Transfer</code> proxy can send gamma with{' '}
            <code>transfer_gamma</code>. A coldkey swap now moves gamma balances too and is refused,
            at announcement with <code>announce_coldkey_swap_v2</code>, when the two coldkeys would
            hold more than 64 deposits on one subnet; a gamma balance at its destination counts as
            funds, as TAO does.
          </p>
          <p>
            A <code>move_gamma</code> from a capped deposit into one with a looser daily spend cap,
            or with none, now fails with <code>GammaDepositDailySpendCapMismatch</code>, and a
            hotkey swap gives such a deposit the moved deposit&apos;s cap.{' '}
            <code>withdraw_gamma</code> takes gamma out from under a cap.
          </p>
          <p>
            SDK users run them with <code>btcli gamma deposit</code>,{' '}
            <code>btcli gamma withdraw</code> and <code>btcli gamma transfer</code>.
          </p>
          <p>
            Minting is unchanged. The release adds the <code>GammaBalances</code> storage item, the{' '}
            <code>GammaDeposited</code>, <code>GammaWithdrawn</code> and{' '}
            <code>GammaTransferred</code> events, and moves <code>GammaRuntimeApi</code> to version
            3 with <code>get_gamma_balances</code>. A hotkey swap can emit{' '}
            <code>GammaDepositDailySpendCapSet</code> for a deposit it tightens. It has no storage
            migrations or parameter changes.
          </p>
          <p>
            The{' '}
            <Link className={styles.inline_link} href='/docs/guides/evm/precompiles/gamma'>
              gamma precompile
            </Link>{' '}
            at <code>0x0000000000000000000000000000000000000814</code> lets EVM accounts and
            contracts mint, hold, move, send and spend gamma, set services, and read deposits,
            balances, spends and services, each call running as the caller&apos;s mapped account.{' '}
            <code>ISubnet</code> adds <code>getSubnetGammaEnabled</code>,{' '}
            <code>setSubnetGammaEnabled</code>, <code>getSubnetEmissionWeightsV2</code> and{' '}
            <code>setSubnetEmissionWeightsV2</code>, and <code>PrecompileEnum</code> adds{' '}
            <code>Gamma</code>. Registering a hashed account&apos;s EVM alias moves the gamma
            balances of the address&apos;s previous mapped account to the registered account, and is
            refused while that mapped account owns a gamma deposit. <code>btcli evm</code> calls now
            refuse a boolean argument they do not recognise instead of reading it as false.
          </p>
          <p>
            V498 raises the runtime spec version from <strong>497</strong> to <strong>498</strong>.
            The transaction version stays at <strong>2</strong>. Once the upgrade activates, refresh
            the runtime metadata and rebuild signing payloads prepared under earlier versions.
            Regenerate and review any pending root parameter proposals before continuing approvals.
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
            It also adds <code>btcli service</code> and <code>bittensor.services</code>, which list
            the services subnets publish and call their operations from the OpenAPI specs they name,
            signing each request with the caller’s hotkey and paying in gamma. The{' '}
            <Link className={styles.inline_link} href='/docs/guides/services'>
              services guide
            </Link>{' '}
            describes both.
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
