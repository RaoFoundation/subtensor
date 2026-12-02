import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../v436-upgrade/page.module.css';
import layout from './page.module.css';

export const metadata: Metadata = {
  title: 'The V498 Upgrade — Transferable Gamma, Gamma EVM Precompile, and Subnet Services',
  description:
    'V498 makes Gamma transferable between coldkeys, adds the Gamma EVM precompile (0x0814), ' +
    'ships btcli service and bittensor.services for OpenAPI subnet services, adds emission ' +
    'weights runtime API v2, discards unrevealable weight commits on hotkey swap, and releases ' +
    'Python SDK 11.3.8 with btcli overview, bulk stake removal, and RTL terminal fixes.',
  alternates: {canonical: '/releases/v498-upgrade'},
};

const DocLink = ({href, children}: {href: string; children: React.ReactNode}) => (
  <Link href={href} className={styles.inline_link}>
    {children}
  </Link>
);

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={`${styles.page_container} ${layout.page}`}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V498 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Transferable Gamma · Gamma EVM precompile · btcli service &amp; bittensor.services ·
            Runtime spec 498 · Python SDK 11.3.8
          </p>
        </section>

        <section className={styles.section} id='gamma'>
          <h2 className={styles.subtitle}>
            Gamma end-to-end: transferable balances, EVM precompile, and subnet services
          </h2>
          <p>
            V498 turns Gamma into a complete credit and service layer across the native runtime, the
            EVM, the CLI, and the Python SDK. Coldkeys can now hold Gamma balances outside any
            hotkey deposit and transfer credits directly to other coldkeys, smart contracts can
            mint, transfer, spend, and query Gamma through the new{' '}
            <DocLink href='/docs/guides/evm/precompiles/gamma'>
              <code>IGamma</code> precompile
            </DocLink>{' '}
            at <code>0x0814</code>, and <code>btcli service</code> / <code>bittensor.services</code>{' '}
            turn any subnet&apos;s published OpenAPI 3 service into typed CLI commands and agent
            tool schemas paid in Gamma.
          </p>
          <p>
            Alongside the Gamma release, V498 bumps <code>SubnetInfoRuntimeApi</code> to version 4
            with per-target-subnet Gamma shares in <code>get_subnet_emission_weights_v2</code>,
            clears unrevealable hash weight commitments during hotkey swaps, and ships{' '}
            <strong>Python SDK 11.3.8</strong> with <code>btcli overview</code>, bulk{' '}
            <code>btcli stake remove --all</code> sweeps, and RTL subnet symbol fixes.
          </p>
          <div className={layout.table_scroller}>
            <table className={styles.metrics_table}>
              <thead>
                <tr>
                  <th>Area</th>
                  <th>Before V498</th>
                  <th>After V498</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>Coldkey Gamma balances &amp; transfers</td>
                  <td>Gamma lived only in hotkey deposits and could not leave its coldkey</td>
                  <td>
                    <code>GammaBalances</code> storage plus <code>deposit_gamma</code>,{' '}
                    <code>withdraw_gamma</code>, and <code>transfer_gamma</code> across coldkeys
                  </td>
                </tr>
                <tr>
                  <td>EVM access to Gamma</td>
                  <td>
                    No Gamma precompile; Gamma controls absent from <code>ISubnet</code>
                  </td>
                  <td>
                    <code>IGamma</code> at <code>0x0814</code> (10 calls, 8 views/simulations) and
                    Gamma / V2 emission weight methods on <code>ISubnet</code>
                  </td>
                </tr>
                <tr>
                  <td>Calling Gamma-paid subnet services</td>
                  <td>
                    Callers parsed service specs and signed <code>btauth/1</code> requests by hand
                  </td>
                  <td>
                    <code>btcli service</code> and <code>bittensor.services</code> discover
                    services, validate OpenAPI 3 specs, sign requests, and emit agent tool schemas
                  </td>
                </tr>
                <tr>
                  <td>Emission weights runtime API</td>
                  <td>
                    <code>get_subnet_emission_weights</code> returned the five base slots only
                  </td>
                  <td>
                    <code>SubnetInfoRuntimeApi</code> v4 adds{' '}
                    <code>get_subnet_emission_weights_v2</code> with per-subnet Gamma shares
                  </td>
                </tr>
                <tr>
                  <td>Hotkey swap weight commits</td>
                  <td>Pending hash commits tied to the old hotkey remained unrevealable</td>
                  <td>
                    Hotkey swaps discard pending hash commits for the old hotkey on affected subnets
                    so the replacement hotkey can recommit immediately
                  </td>
                </tr>
                <tr>
                  <td>Python SDK &amp; CLI (11.3.8)</td>
                  <td>
                    No unified registration table, single-position unstake only, RTL reordering
                  </td>
                  <td>
                    Adds <code>btcli service</code>, <code>btcli overview</code>, bulk{' '}
                    <code>btcli stake remove --all</code> sweeps, and RTL bidi / Ogham symbol fixes
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>

        <section className={styles.section} id='gamma-transfers'>
          <h2 className={styles.subtitle}>Transferable Gamma and coldkey balances</h2>
          <p>
            A coldkey can now hold Gamma on a subnet without tying it to a hotkey, stored in{' '}
            <code>GammaBalances(netuid, coldkey)</code>. Gamma sent to a coldkey lands in its
            balance by default — just as TAO lands in a free balance — and cannot be spent until
            moved into a hotkey deposit. Hotkeys still spend only from deposits, so existing
            services and billing flows do not change.
          </p>
          <ul className={`${styles.list} ${layout.bullets}`}>
            <li>
              <strong>
                <code>deposit_gamma(hotkey, netuid, amount, daily_spend_cap)</code>
              </strong>{' '}
              (call index <strong>175</strong>): moves up to <code>amount</code> from the
              coldkey&apos;s balance to its deposit at <code>hotkey</code>, checking{' '}
              <code>daily_spend_cap</code> if the deposit already exists or opening one with it (
              <code>None</code> for uncapped).
            </li>
            <li>
              <strong>
                <code>withdraw_gamma(hotkey, netuid, amount)</code>
              </strong>{' '}
              (call index <strong>176</strong>): moves up to <code>amount</code> from a deposit back
              to the coldkey&apos;s balance, closing the deposit when emptied and taking Gamma out
              from under any daily spend cap.
            </li>
            <li>
              <strong>
                <code>
                  transfer_gamma(destination_coldkey, origin_hotkey, destination_hotkey, netuid,
                  amount)
                </code>
              </strong>{' '}
              (call index <strong>177</strong>): sends exactly <code>amount</code> (minimum{' '}
              <strong>0.1 Gamma</strong>, preventing dust) from the signer&apos;s balance or origin
              deposit to another coldkey&apos;s balance or deposit. Transfers to the signer&apos;s
              own coldkey fail with <code>InvalidValue</code>.
            </li>
            <li>
              <strong>Third-party deposit limits and coldkey swaps:</strong> another coldkey can
              open a deposit for a recipient only at an unowned hotkey (or one owned by the
              recipient), only while the recipient holds fewer than <strong>32</strong> deposits
              across all subnets, and not while the recipient has a coldkey swap announced,
              disputed, or reserved as a destination. Coldkey swaps now move{' '}
              <code>GammaBalances</code> alongside TAO (treating destination balances as funds) and
              are refused at <code>announce_coldkey_swap_v2</code> with{' '}
              <code>TooManyGammaDeposits</code> if combined deposits on any subnet would exceed 64.
            </li>
            <li>
              <strong>Spend-cap enforcement and proxies:</strong> <code>move_gamma</code> from a
              capped deposit into a deposit with a looser cap (or no cap) now fails with{' '}
              <code>GammaDepositDailySpendCapMismatch</code>, and a hotkey swap tightens such a
              destination deposit to the moved deposit&apos;s cap while emitting{' '}
              <code>GammaDepositDailySpendCapSet</code>. <code>deposit_gamma</code> and{' '}
              <code>withdraw_gamma</code> sit in <code>GammaCreditCalls</code> (<code>Any</code> /{' '}
              <code>NonCritical</code> proxies), while <code>transfer_gamma</code> sits in{' '}
              <code>GammaTransferCalls</code> so <code>Transfer</code> proxies can send Gamma.
            </li>
          </ul>
          <Code
            language='bash'
            code={`# Inspect both hotkey deposits and unallocated coldkey Gamma balances
btcli gamma list
btcli query gamma-balances

# Move Gamma between deposits and your coldkey balance
btcli gamma withdraw --netuid 1 --hotkey HOTKEY --amount-gamma 5
btcli gamma deposit --netuid 1 --hotkey OTHER_HOTKEY --all

# Send Gamma to another coldkey's balance (or straight from a deposit)
btcli gamma transfer --netuid 1 --dest-coldkey THEIR_COLDKEY --amount-gamma 5
btcli gamma transfer --netuid 1 --dest-coldkey THEIR_COLDKEY --origin-hotkey HOTKEY --amount-gamma 5`}
          />
          <p>
            Minting (<code>mint_gamma</code> and <code>mint_gamma_with_stake</code>) is unchanged.
            The release adds events <code>GammaDeposited</code>, <code>GammaWithdrawn</code>, and{' '}
            <code>GammaTransferred</code>, and moves <code>GammaRuntimeApi</code> to version{' '}
            <strong>3</strong> with <code>get_gamma_balances</code>. See the{' '}
            <DocLink href='/docs/guides/gamma'>Gamma guide</DocLink> and{' '}
            <DocLink href='/docs/guides/proxies'>proxies guide</DocLink> for full details.
          </p>
        </section>

        <section className={styles.section} id='gamma-evm'>
          <h2 className={styles.subtitle}>
            Gamma from the EVM: <code>IGamma</code> (<code>0x0814</code>) and <code>ISubnet</code>
          </h2>
          <p>
            The new{' '}
            <DocLink href='/docs/guides/evm/precompiles/gamma'>
              <code>IGamma</code> precompile
            </DocLink>{' '}
            at <code>0x0000000000000000000000000000000000000814</code> (
            <code>PrecompileEnum::Gamma</code>) exposes the full signed Gamma lifecycle and read
            surface to EVM accounts and smart contracts, dispatching every state-changing call as
            the caller&apos;s mapped account:
          </p>
          <ul className={`${styles.list} ${layout.bullets}`}>
            <li>
              <strong>State-changing calls:</strong> <code>mintGamma</code>,{' '}
              <code>mintGammaWithStake</code>, <code>moveGamma</code>,{' '}
              <code>closeGammaDeposit</code>, <code>setGammaDepositDailySpendCap</code>,{' '}
              <code>depositGamma</code>, <code>withdrawGamma</code>, <code>transferGamma</code>,{' '}
              <code>spendGamma</code>, and <code>setService</code>. Optional arguments use a{' '}
              <code>has…</code> boolean paired with a value; runtime rejections revert atomically.
            </li>
            <li>
              <strong>Views and simulations:</strong> <code>getGammaDeposit</code> (returning owner,
              balance, cap, and immediately spendable amount), <code>getGammaDepositHotkeys</code>,{' '}
              <code>getGammaBalance</code>, <code>getGammaSpent</code>, <code>getService</code>,{' '}
              <code>getGammaEnabled</code>, <code>simMintGamma</code>, and{' '}
              <code>simMintGammaWithStake</code>.
            </li>
            <li>
              <strong>
                <DocLink href='/docs/guides/evm/precompiles/subnet'>
                  <code>ISubnet</code>
                </DocLink>{' '}
                additions:
              </strong>{' '}
              <code>getSubnetGammaEnabled</code>, <code>setSubnetGammaEnabled</code>,{' '}
              <code>getSubnetEmissionWeightsV2</code>, and <code>setSubnetEmissionWeightsV2</code>.
            </li>
          </ul>
          <p>
            A smart contract can mint Gamma for an end user in a single atomic transaction by
            minting into a contract-owned pool hotkey deposit and transferring the minted balance to
            the user&apos;s deposit — if the transfer reverts, the mint rolls back with it:
          </p>
          <Code
            language='solidity'
            code={`IGamma gamma = IGamma(IGAMMA_ADDRESS);
gamma.mintGamma(poolHotkey, netuid, amountRao, minGammaOut, false, 0);
(, , uint64 minted, , , ) = gamma.getGammaDeposit(netuid, poolHotkey);
gamma.transferGamma(user, true, poolHotkey, true, userHotkey, netuid, minted);`}
          />
          <p>
            <strong>Hashed EVM aliases &amp; SDK ABIs:</strong> registering a hashed account&apos;s
            EVM alias sweeps <code>GammaBalances</code> from the address&apos;s legacy mapped
            account into the registered account and refuses registration while that mapped account
            holds a Gamma deposit (register hashed accounts before sharing their EVM address). The
            updated <code>gamma.json</code> and <code>subnet.json</code> ABIs are vendored into the
            Python SDK, and <code>btcli evm</code> calls now reject unrecognized boolean arguments
            instead of treating them as false.
          </p>
        </section>

        <section className={styles.section} id='subnet-services'>
          <h2 className={styles.subtitle}>
            Usable Gamma services in <code>btcli service</code> and <code>bittensor.services</code>
          </h2>
          <p>
            Subnets publish paid HTTP services on chain by committing a services document URL that
            points to OpenAPI 3 specs and accepts <code>btauth/1</code> requests backed by Gamma.
            V498 ships a built-in client in both <code>btcli service</code> and{' '}
            <code>bittensor.services</code> so humans, scripts, and agents can discover and invoke
            published subnet services without reading custom docs or hand-crafting signed HTTP
            requests.
          </p>
          <Code
            language='bash'
            code={`# Discover usable published services (--all includes unusable ones with reasons)
btcli service list
btcli service show --netuid 1

# Inspect an operation's typed flags, pay in Gamma, and call it
btcli service call --netuid 1 create-chat-completion --help
btcli gamma spend --netuid 1 --service-hotkey SERVICE --amount-gamma 5 -H HOTKEY
btcli service call --netuid 1 -H HOTKEY create-chat-completion \\
  --model m --messages '[{"role": "user", "content": "Hi"}]'
btcli service balance --netuid 1 -H HOTKEY`}
          />
          <Code
            language='python'
            code={`published = await bt.services.discover(client)
service = await bt.services.load(client, netuid=1)
tools = service.tools()  # [{"name", "description", "input_schema"}] for agents

signer = await bt.http_auth.prepare_signer(wallet, client=client)
response = await service.call(
    "createChatCompletion",
    {"model": "m", "messages": [{"role": "user", "content": "Hi"}]},
    signer=signer,
)
balance = await service.balance(signer=signer)`}
          />
          <p>
            The client verifies chain-committed <code>publishers</code> before trusting a service
            document, binds each signed <code>btauth/1</code> request to the receiver hotkey, target
            URL, and body, restricts production calls to HTTPS on public hosts with no signed
            redirects, and parses JSON or YAML OpenAPI 3 specs under a bounded 200,000-item
            resolution budget. Pass <code>--json</code> for structured responses and
            machine-readable error codes, or <code>--inputs</code> / <code>--file</code> /{' '}
            <code>--out</code> for JSON objects, uploads, and binary/streamed answers. See the{' '}
            <DocLink href='/docs/guides/services'>services guide</DocLink>.
          </p>
        </section>

        <section className={styles.section} id='emission-weights-api'>
          <h2 className={styles.subtitle}>Emission weights runtime API v2</h2>
          <p>
            <code>SubnetInfoRuntimeApi</code> moves to version <strong>4</strong> with{' '}
            <code>get_subnet_emission_weights_v2</code>, returning a subnet&apos;s five base
            emission slots alongside its per-target-subnet Gamma shares (the portion of emission
            buying each target subnet&apos;s Gamma). The v1 method{' '}
            <code>get_subnet_emission_weights</code> remains served and is now deprecated.
          </p>
          <p>
            The Python SDK&apos;s emission weights read and <code>SetSubnetEmissionWeights</code>{' '}
            intent now call V2 and fall back automatically to V1 plus the{' '}
            <code>SubnetGammaEmission</code> storage read against pre-V498 runtimes. See the{' '}
            <DocLink href='/docs/guides/etao'>eTAO guide</DocLink>.
          </p>
        </section>

        <section className={styles.section} id='validator-hotkey-swaps'>
          <h2 className={styles.subtitle}>
            Validator action: recommit pending weights after a hotkey swap
          </h2>
          <p>
            Once V498 activates, a successful hotkey swap (both <code>swap_hotkey</code> and{' '}
            <code>swap_hotkey_v2</code>, subnet-scoped and full) discards pending hash-based weight
            commitments signed by the old hotkey across all active mechanisms on each affected
            subnet. Those hashes include the original signer and could never be revealed by the
            replacement hotkey. Untouched subnets and commitments already signed by the replacement
            hotkey are preserved.
          </p>
          <p>
            <strong>After a hotkey swap on V498:</strong> submit fresh hash-based weight commitments
            signed by the replacement hotkey for each affected subnet and mechanism whose pending
            update you still want to publish, then reveal during the new commitment&apos;s reveal
            window.
          </p>
        </section>

        <section className={styles.section} id='python-sdk'>
          <h2 className={styles.subtitle}>
            Python SDK 11.3.8: <code>btcli overview</code>, bulk unstake sweeps, and RTL fixes
          </h2>
          <p>
            Alongside <code>btcli service</code>, <code>bittensor.services</code>, and the new Gamma
            balance/transfer commands, Python SDK <strong>11.3.8</strong> (accompanied by{' '}
            <code>bittensor-core</code> <strong>0.1.15</strong>) ships three major CLI updates:
          </p>
          <ul className={`${styles.list} ${layout.bullets}`}>
            <li>
              <strong>
                <code>btcli overview</code>:
              </strong>{' '}
              top-level registration table listing every UID held by local and on-chain owned
              hotkeys with activity, stake, incentive, emission per tempo, dividends, validator
              permit, and last-update age read at a single pinned block, supporting <code>-w</code>,{' '}
              <code>--all</code>, <code>--netuid</code>, and <code>--json</code>.
            </li>
            <li>
              <strong>
                Bulk <code>btcli stake remove --all</code> sweeps:
              </strong>{' '}
              explicit opt-in sweep flags <code>--all --all-positions -w NAME</code> (one wallet)
              and <code>--all --all-wallets</code> (all local wallets, with <code>--exclude</code>{' '}
              and <code>--include-small</code>), with per-wallet atomic batching, lock/collateral
              and root unlock filtering, and per-extrinsic weight-limit preflight checks. See the{' '}
              <DocLink href='/docs/guides/staking'>staking guide</DocLink>.
            </li>
            <li>
              <strong>RTL terminal rendering fixes:</strong> isolates right-to-left Hebrew/Arabic
              subnet token symbols (subnets 25–80) with LRM marks so amounts and SS58 addresses no
              longer swap columns, preserves subnet 90&apos;s Ogham space mark (<code>U+1680</code>
              ), and sanitizes on-chain subnet names to single-line terminal text.
            </li>
          </ul>
          <Code
            language='bash'
            code={`uv pip install "bittensor==11.3.8"
btcli --version`}
          />
        </section>

        <section className={styles.section} id='compatibility'>
          <h2 className={styles.subtitle}>Scope, versions, and on-chain summary</h2>
          <p>
            V498 raises the runtime <code>spec_version</code> from <strong>497</strong> to{' '}
            <strong>498</strong> and keeps <code>transaction_version</code> at <strong>2</strong>.
            There are no storage migrations. Once the upgrade activates, refresh runtime metadata
            and rebuild signing payloads prepared under earlier versions, and regenerate and review
            any pending root parameter proposals before continuing approvals. See the{' '}
            <DocLink href='/releases/v497-upgrade'>V497 release notes</DocLink> for the sudo signing
            safeguards carried forward.
          </p>
          <div className={layout.table_scroller}>
            <table className={styles.metrics_table}>
              <thead>
                <tr>
                  <th>Surface</th>
                  <th>Additions in V498</th>
                </tr>
              </thead>
              <tbody>
                <tr>
                  <td>
                    Extrinsics (<code>SubtensorModule</code>)
                  </td>
                  <td>
                    <code>deposit_gamma</code> (175), <code>withdraw_gamma</code> (176),{' '}
                    <code>transfer_gamma</code> (177)
                  </td>
                </tr>
                <tr>
                  <td>Storage</td>
                  <td>
                    <code>SubtensorModule.GammaBalances(netuid, coldkey)</code>
                  </td>
                </tr>
                <tr>
                  <td>Events</td>
                  <td>
                    <code>GammaDeposited</code>, <code>GammaWithdrawn</code>,{' '}
                    <code>GammaTransferred</code> (plus <code>GammaDepositDailySpendCapSet</code>{' '}
                    emitted when a hotkey swap tightens a cap)
                  </td>
                </tr>
                <tr>
                  <td>Runtime APIs</td>
                  <td>
                    <code>GammaRuntimeApi</code> v3 (<code>get_gamma_balances</code>),{' '}
                    <code>SubnetInfoRuntimeApi</code> v4 (
                    <code>get_subnet_emission_weights_v2</code>)
                  </td>
                </tr>
                <tr>
                  <td>EVM Precompiles</td>
                  <td>
                    <code>IGamma</code> at <code>0x0000000000000000000000000000000000000814</code> (
                    <code>PrecompileEnum::Gamma</code>); <code>ISubnet</code> Gamma and V2 emission
                    weight methods
                  </td>
                </tr>
                <tr>
                  <td>Proxy Filters</td>
                  <td>
                    <code>GammaCreditCalls</code> adds <code>deposit_gamma</code> /{' '}
                    <code>withdraw_gamma</code>; <code>GammaTransferCalls</code> exposes{' '}
                    <code>transfer_gamma</code> to <code>Transfer</code> proxies
                  </td>
                </tr>
              </tbody>
            </table>
          </div>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
