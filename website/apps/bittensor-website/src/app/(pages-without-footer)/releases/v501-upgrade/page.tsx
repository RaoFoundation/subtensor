import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';

export const metadata: Metadata = {
  title: 'The V501 Upgrade: Shorts-Only Lending',
  description:
    'Runtime spec 501 adds synthetic shorts of subnet alpha, off until root enables them, ' +
    'and Python SDK 11.3.9 with the bindings for this runtime.',
  alternates: {canonical: '/releases/v501-upgrade'},
};

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={styles.page_container}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V501 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Runtime spec 501 · Python SDK 11.3.9 · Proposed upgrade
          </p>
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>What changes on chain</h2>
          <p>
            V501 raises the runtime spec version to <strong>501</strong>. The transaction version
            stays at <strong>2</strong>. The release adds one pallet, <code>Lending</code>, at
            pallet index 34. The pallet lets an account open a short on the alpha of a subnet.
          </p>
          <p>
            Shorting is <strong>off</strong> when the upgrade activates. No short can open until a
            root call turns it on. No activation date is announced here.
          </p>
          <p>
            Wallets and indexers should refresh their runtime metadata at activation. Signers should
            rebuild any signing payloads prepared under an older runtime.
          </p>
        </section>

        <section className={styles.section} id='shorts'>
          <h2 className={styles.subtitle}>How a short works</h2>
          <p>
            <code>open_short</code> mints an amount of alpha and sells it into the subnet pool with
            the normal swap. The TAO from the sale and the collateral of the holder are locked in an
            account that belongs to that position. The short owes the minted alpha back.
          </p>
          <p>
            The short pays interest on the value of its debt. The rate starts at 20% a year, or at
            the staker yield of the subnet plus 5 points if that is higher. It rises when the debt
            is worth more than the locked TAO, and it is at most 200% a year. Interest is taken from
            the collateral four times a day and burned. A raise of a rate parameter by root applies
            after three days.
          </p>
          <p>A short ends in one of four ways:</p>
          <ul>
            <li>
              <strong>Close.</strong> The holder calls <code>close_short</code>. The chain buys the
              alpha back, burns it and returns the rest of the locked TAO.
            </li>
            <li>
              <strong>Expiry.</strong> After seven days the chain closes the short in the same way.
            </li>
            <li>
              <strong>Default.</strong> When the collateral is spent, the sale proceeds buy back
              what they can. The holder gets what is left.
            </li>
            <li>
              <strong>Deregistration.</strong> When the subnet is dissolved, each short pays the
              value of its debt at the moving price of the subnet to the stakers of the subnet and
              gets the rest back.
            </li>
          </ul>
          <p>
            The holder can add collateral with <code>add_collateral</code>. Collateral and proceeds
            cannot be withdrawn while the short is open. The proceeds of all open shorts of a subnet
            are limited to 1% of the TAO in its pool.
          </p>
        </section>

        <section className={styles.section} id='prices'>
          <h2 className={styles.subtitle}>Prices</h2>
          <p>
            The release adds no price average. Inside lending, the price is the spot price of the
            subnet pool. The size and the cover of a new short use the price before the sale of the
            short. Interest is counted for each block at the price of that block, so a price move
            that lasts one block changes the interest of one block.
          </p>
          <p>
            A dissolution settles the shorts at the moving price of the subnet, the same price that
            ranks subnets for deregistration. Emission and the choice of the subnet to deregister do
            not change.
          </p>
        </section>

        <section className={styles.section} id='integrators'>
          <h2 className={styles.subtitle}>For wallets, indexers and signers</h2>
          <ul>
            <li>
              New calls: <code>Lending.open_short</code>, <code>Lending.add_collateral</code>,{' '}
              <code>Lending.close_short</code>, and four root calls of the <code>Lending</code>{' '}
              pallet.
            </li>
            <li>
              New runtime API: <code>LendingRuntimeApi</code>, with the parameters, the market of a
              subnet, the positions of an account and quotes for an open and a close.
            </li>
            <li>
              A coldkey swap moves the shorts of the old coldkey to the new one. The swap is refused
              if both coldkeys hold shorts.
            </li>
            <li>
              The non-transfer, non-fungible and non-critical proxy types cannot make lending calls.
            </li>
          </ul>
          <p>
            See the{' '}
            <Link
              className={styles.inline_link}
              href='https://github.com/RaoFoundation/subtensor/blob/main/docs/lending/SPEC-v2.3.md'
            >
              lending specification
            </Link>{' '}
            for every rule and parameter, and the{' '}
            <Link className={styles.inline_link} href='/releases/v497-upgrade'>
              V497 release notes
            </Link>{' '}
            for the previous runtime.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>Python SDK 11.3.9</h2>
          <p>
            This package release has the generated bindings for runtime spec 501 and a description
            of each new chain error. It adds no command and no helper for lending: use the raw call
            interface. <code>bittensor-core</code> 0.1.16 accompanies this release with no native
            code changes.
          </p>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
