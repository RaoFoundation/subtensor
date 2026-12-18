import FadeInWrapper from '@/app/components/FadeInWrapper';
import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import {Suspense} from 'react';
import styles from '../../v436-upgrade/page.module.css';
import layout from './page.module.css';

const SDK_VERSION = '11.3.12';
const CORE_VERSION = '0.1.19';
export const metadata: Metadata = {
  title: 'The V503 Upgrade: Lending on Subnet Alpha, Shorts, Longs and Buying Longs',
  description:
    'V503 adds the Lending pallet: shorts, longs and buying longs on the alpha of a subnet, ' +
    'each off until root turns it on. This page explains all three in plain words with worked ' +
    'examples, the interest rate, the cover rules, every setting, the calls, events and runtime ' +
    'API, the upgrade notes and the risks. Python SDK ' +
    SDK_VERSION +
    ' adds btcli lending.',
  alternates: {canonical: '/releases/v503-upgrade/lending'},
};

const IMAGES = '/images/content/v502-lending';
const GITHUB_SPECS = 'https://github.com/RaoFoundation/subtensor/blob/main/docs/lending';

const DocLink = ({href, children}: {href: string; children: React.ReactNode}) => (
  <Link href={href} className={styles.inline_link}>
    {children}
  </Link>
);

const Anchor = ({href, children}: {href: string; children: React.ReactNode}) => (
  <a href={href} className={styles.inline_link}>
    {children}
  </a>
);

const Figure = ({
  src,
  alt,
  width,
  height,
  children,
}: {
  src: string;
  alt: string;
  width: number;
  height: number;
  children: React.ReactNode;
}) => (
  <figure className={layout.figure}>
    <img src={`${IMAGES}/${src}`} alt={alt} width={width} height={height} loading='lazy' />
    <figcaption className={styles.graph_caption}>{children}</figcaption>
  </figure>
);

const Note = ({title, children}: {title: string; children: React.ReactNode}) => (
  <aside className={layout.callout}>
    <p className={layout.callout_title}>{title}</p>
    {children}
  </aside>
);

const Formula = ({children}: {children: string}) => (
  <pre className={layout.formula}>{children}</pre>
);

const Table = ({children}: {children: React.ReactNode}) => (
  <div className={layout.table_scroller}>
    <table className={styles.metrics_table}>{children}</table>
  </div>
);

export default function Page() {
  return (
    <Suspense fallback={<div style={{minHeight: '100vh', backgroundColor: 'white'}} />}>
      <FadeInWrapper className={`${styles.page_container} ${layout.page}`}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V503 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Lending on subnet alpha: shorts, longs and buying longs · Runtime spec 503 · Python SDK{' '}
            {SDK_VERSION}
          </p>
        </section>

        <section className={styles.section} id='overview'>
          <h2 className={styles.subtitle}>Overview</h2>
          <div className={layout.prose}>
            <p>
              V503 adds <strong>lending</strong> to the pools of subnets. A new pallet,{' '}
              <code>Lending</code>, at pallet index 35, lets an account open three kinds of position
              on the alpha of a subnet:
            </p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                A <strong>short</strong> is a bet that the alpha price of a subnet falls. The chain
                takes alpha out of the pool and sells it back into the pool. The holder locks TAO as
                collateral and owes the alpha back.
              </li>
              <li>
                A <strong>long</strong> is a TAO loan from the subnet pool against alpha collateral.
                A holder of alpha, for example a subnet team, gets TAO without a sale of alpha, and
                the open does not move the price. <code>btcli</code> calls it a <em>borrow</em>.
              </li>
              <li>
                A <strong>buying long</strong> is a long whose TAO is not paid out. The chain spends
                it on more alpha from the same pool and locks that alpha with the collateral. It is
                a bet that the alpha price rises. <code>btcli</code> calls it a <em>long</em>.
              </li>
            </ul>
            <p>
              All three pay interest, which is burned, have a collateral that is fixed at the open
              with no top-up, and end after at most 7 days. The upgrade does not change emission,
              and it does not change which subnet is removed first. It has thirteen calls: six for
              holders and seven that only root can make. It also adds a runtime API,{' '}
              <code>LendingRuntimeApi</code>, and touches four existing things: a coldkey swap, a
              hotkey swap, the removal of a subnet and three proxy types.
            </p>
          </div>
          <Note title='All three kinds start switched off'>
            <p>
              Shorting, longing and buying long each have their own root switch, and{' '}
              <strong>all three are off</strong> when the upgrade activates. No position can open
              until a root call turns its kind on. A switch stops new opens only: positions that are
              open still close, pay interest, end and settle. This page announces no activation
              date.
            </p>
          </Note>
          <Table>
            <thead>
              <tr>
                <th></th>
                <th>Short</th>
                <th>Long</th>
                <th>Buying long</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>In btcli</td>
                <td>
                  <code>lending short</code>
                </td>
                <td>
                  <code>lending borrow</code>
                </td>
                <td>
                  <code>lending long</code>
                </td>
              </tr>
              <tr>
                <td>What the holder gets</td>
                <td>A gain when the alpha price falls</td>
                <td>TAO in the free balance, to use or withdraw</td>
                <td>A gain in alpha when the alpha price rises. No TAO is paid out</td>
              </tr>
              <tr>
                <td>What the chain does at the open</td>
                <td>
                  Takes alpha and TAO out of the pool in the pool&apos;s own ratio and sells the
                  alpha back into the pool
                </td>
                <td>Takes TAO and alpha out of the pool in the pool&apos;s own ratio</td>
                <td>
                  Takes TAO and alpha out of the pool in the pool&apos;s own ratio, then buys alpha
                  with the TAO
                </td>
              </tr>
              <tr>
                <td>Collateral</td>
                <td>TAO, locked with the TAO from the sale</td>
                <td>Alpha, taken from the holder&apos;s stake on a hotkey</td>
                <td>Alpha from the holder&apos;s stake, and the alpha the lifted TAO buys</td>
              </tr>
              <tr>
                <td>Interest is paid from</td>
                <td>The TAO collateral. It is burned</td>
                <td>The alpha collateral. The chain sells a little of it and burns the TAO</td>
                <td>The locked alpha. The chain sells a little of it and burns the TAO</td>
              </tr>
              <tr>
                <td>Size limit on a subnet</td>
                <td>Sale proceeds of all shorts: at most 1% of the pool TAO</td>
                <td colSpan={2}>
                  Lifted TAO of all longs and buying longs together: at most 1% of the pool TAO
                </td>
              </tr>
              <tr>
                <td>Smallest position</td>
                <td>10 TAO of alpha at the spot price</td>
                <td colSpan={2}>10 TAO lifted</td>
              </tr>
              <tr>
                <td>Longest life</td>
                <td>7 days. Then the chain closes it</td>
                <td colSpan={2}>7 days. Then it defaults</td>
              </tr>
              <tr>
                <td>Calls</td>
                <td>
                  <code>open_short</code>, <code>close_short</code>
                </td>
                <td>
                  <code>open_long</code>, <code>close_long</code>
                </td>
                <td>
                  <code>open_buy_long</code>, <code>close_buy_long</code>
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              Wherever this page says <em>long</em> without more, it means the second kind, whose
              calls are <code>open_long</code> and <code>close_long</code>. A coldkey can hold one
              short, one long and one buying long on a subnet, and at most 32 positions in all.
              Positions are refused on the root subnet and on subnets with a stable one-for-one
              pool.
            </p>
            <p className={layout.subhead}>On this page</p>
            <ul className={layout.contents}>
              <li>
                <Anchor href='#lifecycle'>The life of a position</Anchor>
              </li>
              <li>
                <Anchor href='#shorts'>Shorts, with a worked example</Anchor>
              </li>
              <li>
                <Anchor href='#longs'>Longs and buying longs, with worked examples</Anchor>
              </li>
              <li>
                <Anchor href='#interest'>How the interest rate works</Anchor>
              </li>
              <li>
                <Anchor href='#cover'>Cover rules and size limits</Anchor>
              </li>
              <li>
                <Anchor href='#removal'>Removal of a subnet</Anchor>
              </li>
              <li>
                <Anchor href='#parameters'>Parameters</Anchor>
              </li>
              <li>
                <Anchor href='#reference'>Calls, events, errors and runtime API</Anchor>
              </li>
              <li>
                <Anchor href='#sdk'>Python SDK and btcli</Anchor>
              </li>
              <li>
                <Anchor href='#upgrade'>Migration and upgrade notes</Anchor>
              </li>
              <li>
                <Anchor href='#risks'>Risks</Anchor>
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='lifecycle'>
          <h2 className={styles.subtitle}>The life of a position</h2>
          <div className={layout.prose}>
            <p>
              A position is opened once, with a collateral that is fixed at that moment. It then
              pays interest at regular charges until it ends. Each kind has a small number of ways
              to end, and each way retires the position in full. There is no partial close, no
              increase, no top-up and no withdrawal of collateral.
            </p>
          </div>
          <Figure
            src='position-lifecycle.png'
            alt='Three rows. Short: open_short lifts alpha and TAO out of the pool and sells the alpha into it, and locks the proceeds with the collateral; while the short is open interest is taken from the collateral at a random block of each 6-hour window; the short ends by a close by the holder, by an end after 7 days, by a default, or when the subnet is removed. Long: open_long locks alpha and pays the lifted TAO to the holder; while the long is open the chain sells a little collateral at a random block of each window; the long ends by a close by the holder, by a default or an end after 7 days, or when the subnet is removed. Buying long: open_buy_long locks alpha and spends the lifted TAO on more alpha; it is charged and ends like a long, and closes by a sale of locked alpha.'
            width={2091}
            height={2351}
          >
            The life of a short (top), of a long (middle) and of a buying long (bottom), with the
            launch settings.
          </Figure>
          <div className={layout.prose}>
            <p className={layout.subhead}>Words used on this page</p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Word</th>
                <th>Meaning</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Alpha</td>
                <td>The token of one subnet.</td>
              </tr>
              <tr>
                <td>Pool</td>
                <td>
                  The TAO and the alpha that a subnet holds for trading. Every stake and unstake is
                  a trade against it.
                </td>
              </tr>
              <tr>
                <td>Spot price</td>
                <td>The price of the pool now, in TAO per alpha.</td>
              </tr>
              <tr>
                <td>Lift</td>
                <td>
                  The TAO and the alpha that the open of a position takes out of the pool. Both
                  leave in the pool&apos;s own ratio, so the price stays where it is and the pool is
                  thinner while the position is open.
                </td>
              </tr>
              <tr>
                <td>
                  <code>q</code>, <code>P</code>, <code>C</code>, <code>L</code>
                </td>
                <td>
                  Of a short: the alpha it owes, the TAO its sale paid (the proceeds), its TAO
                  collateral, and the TAO lifted with the alpha. Of a long or a buying long,{' '}
                  <code>L</code> is the lifted TAO.
                </td>
              </tr>
              <tr>
                <td>Custody</td>
                <td>
                  The account that holds the TAO of a short while it is open. The pallet derives it
                  from the holder, the subnet and the block of the open. The pool&apos;s lifted TAO{' '}
                  <code>L</code> sits there too, but it belongs to the pool.
                </td>
              </tr>
              <tr>
                <td>
                  <code>A</code>
                </td>
                <td>The alpha collateral of a long or a buying long.</td>
              </tr>
              <tr>
                <td>Charge</td>
                <td>
                  The interest charge of a position. The chain cuts its blocks into windows of 1,800
                  blocks (6 hours). A position is charged once in each window after the one it
                  opened in, at a random block of the window.
                </td>
              </tr>
              <tr>
                <td>Default</td>
                <td>
                  The end of a position that can no longer pay. The chain settles it from what the
                  position holds. Nothing more is asked of the holder.
                </td>
              </tr>
              <tr>
                <td>Root proportion</td>
                <td>
                  A number from 0 to 1 that the chain already computes for each subnet: the weighted
                  TAO staked on root, divided by that same amount plus the subnet&apos;s total
                  alpha. The interest rate reads it.
                </td>
              </tr>
            </tbody>
          </Table>
        </section>

        <section className={styles.section} id='shorts'>
          <h2 className={styles.subtitle}>Shorts</h2>
          <div className={layout.prose}>
            <p>
              A short sells alpha that it does not have. The chain takes that alpha out of the pool,
              sells it back into the pool at the price of today, and keeps the TAO from the sale
              locked. Later the short buys the same amount of alpha back. If the price fell, the
              buy-back costs less than the sale paid, and the holder keeps the difference.
            </p>
            <ol className={`${styles.list} ${layout.ordered}`}>
              <li>
                <strong>Open.</strong> <code>open_short(netuid, q, collateral, min_tao_out)</code>{' '}
                lifts <code>q</code> alpha, and <code>L</code> TAO in the pool&apos;s ratio, out of
                the pool. It then sells the <code>q</code> alpha into the pool with the normal swap,
                fee included. The sale pays <code>P</code> TAO. The chain locks <code>P</code>, the
                holder&apos;s collateral <code>C</code> and the lifted <code>L</code> in the custody
                account of the position. <code>L</code> belongs to the pool: it is never refunded to
                the holder and never counts toward cover or interest. The open fails if the sale
                would pay less than <code>min_tao_out</code>.
              </li>
              <li>
                <strong>While it is open.</strong> Once in each 6-hour window, at a random block, a
                charge takes interest from <code>C</code> and burns it. This does not lower{' '}
                <code>q</code>: the short still owes all of it. <code>C</code> only falls.
              </li>
              <li>
                <strong>Close.</strong> <code>close_short(netuid, max_tao_in)</code> settles the
                interest from <code>C</code>, buys exactly <code>q</code> alpha back from the pool
                with the normal swap, paying from <code>P</code> first and then from <code>C</code>,
                and pays what is left of <code>P + C</code> to the holder. The alpha goes back into
                the pool, and so does <code>L</code>. The close is paid from custody only. It never
                takes TAO from the free balance. If the buy-back costs more than <code>P + C</code>,
                or more than <code>max_tao_in</code>, the close is refused with{' '}
                <code>CloseInsolvent</code> or <code>SlippageExceeded</code> and changes nothing.
                Interest that <code>C</code> cannot pay is forgiven at a close.
              </li>
              <li>
                {/* PENDING-2: Karl point 2 (caps on excess TAO and alpha restored; excess burned). Check the end-date burn sentence below, and the close sentences of shorts, longs and buying longs. */}
                <strong>End date.</strong> After 50,400 blocks (7 days) the chain makes the same
                full close, with no price limit, at a random block of the day after. If{' '}
                <code>P + C</code> cannot pay for all of <code>q</code>, the short stays open and is{' '}
                <strong>overdue</strong>: it pays the cap rate from then on, and the chain tries the
                full close again after each interest charge. When the chain closes a short at its
                end date, any TAO the pool would gain beyond what the short took out of it when it
                opened is burned, so that no one profits from squeezing a short at its end. The
                holder gets the same refund either way. A holder who wants a price limit closes
                before the 7 days end.
              </li>
              <li>
                <strong>Default.</strong> A short defaults only when a charge leaves <code>C</code>{' '}
                at zero with interest still due. A move of the price alone never defaults a short.
                At a default, <code>P</code> buys back as much of <code>q</code> as it can, with no
                swap fee. That alpha, <code>L</code> and the TAO the buy-back does not spend go into
                the pool. <strong>A default pays nothing back to the holder.</strong>
              </li>
              <li>
                <strong>Subnet removed.</strong> See{' '}
                <Anchor href='#removal'>Removal of a subnet</Anchor>.
              </li>
            </ol>
            <p className={layout.subhead}>How a short is funded</p>
            <p>
              By default a short is funded by a <strong>lift</strong>, as above. Root can switch new
              shorts to a second method with <code>set_short_funding</code>: the chain{' '}
              <em>mints</em> the <code>q</code> alpha, which means it creates new alpha instead of
              lifting it, and burns that alpha again when it is bought back. Minted alpha counts in
              the alpha supply of the subnet while the short is open, so it can move a subnet across
              a halving line of its alpha emission, and a mint that would take the supply past
              21,000,000 alpha is refused. The switch affects new opens only, and each short ends
              the way it opened.
            </p>
          </div>
          <div className={layout.prose}>
            <p className={layout.subhead}>Worked example</p>
            <p>
              A pool holds 50,000 TAO and 500,000 alpha, so the spot price is 0.1 TAO. The base rate
              of the subnet is 18% a year, which is the lowest it can be. The numbers leave out the
              swap fee. The price moves below are from the price just after the open&apos;s own
              sale.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Step</th>
                <th>What happens</th>
                <th>Amount</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Open</td>
                <td>
                  The chain lifts <code>q</code> = 5,000 alpha and 500 TAO out of the pool, and
                  sells the 5,000 alpha. The sale pays <code>P</code>. The price after the sale is
                  0.0980.
                </td>
                <td className={layout.number}>P = 495.00 TAO</td>
              </tr>
              <tr>
                <td>Cover</td>
                <td>
                  The short is 5,000 × 0.1 = 500 TAO in size. Collateral and proceeds must reach 4
                  times that.
                </td>
                <td className={layout.number}>C ≥ 1,505.00 TAO</td>
              </tr>
              <tr>
                <td>Interest</td>
                <td>
                  18% a year on the value of the alpha owed, about 490 TAO after the sale moved the
                  price.
                </td>
                <td className={layout.number}>
                  0.060 TAO each charge
                  <br />
                  1.69 TAO in 7 days
                </td>
              </tr>
              <tr>
                <td>Close, price 20% lower</td>
                <td>The buy-back of 5,000 alpha costs 395.58 TAO. The holder gets 1,602.73 TAO.</td>
                <td className={layout.number}>+97.73 TAO</td>
              </tr>
              <tr>
                <td>Close, price unchanged</td>
                <td>The buy-back costs 495.00 TAO. The holder gets 1,503.31 TAO.</td>
                <td className={layout.number}>−1.69 TAO</td>
              </tr>
              <tr>
                <td>Close, price 30% higher</td>
                <td>The buy-back costs 644.41 TAO. The holder gets 1,353.90 TAO.</td>
                <td className={layout.number}>−151.10 TAO</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              Each close is after 7 days and counts 1.69 TAO of interest. The last column is the
              result against the collateral that the holder locked. The 500 TAO of <code>L</code>{' '}
              goes back into the pool at each close and is not in these amounts.
            </p>
            <p>
              If the price rises to about 3.9 times the price at the open, the buy-back costs more
              than the 2,000 TAO of proceeds and collateral. From there the holder cannot close. The
              short keeps paying interest until the price comes back or the collateral runs out. The
              most the holder can lose is the collateral.
            </p>
          </div>
        </section>

        <section className={styles.section} id='longs'>
          <h2 className={styles.subtitle}>Longs and buying longs</h2>
          <div className={layout.prose}>
            <p>
              A long borrows TAO from the pool of a subnet. The borrower locks alpha as collateral.
              The pool does not sell anything: the chain takes the TAO out of the pool together with
              a matching amount of alpha, so the two reserves keep their ratio and the price does
              not move. The pool is a little thinner while the long is open.
            </p>
            <ol className={`${styles.list} ${layout.ordered}`}>
              <li>
                <strong>Open.</strong>{' '}
                <code>open_long(netuid, lifted_tao, collateral_alpha, hotkey)</code> takes{' '}
                <code>A</code> alpha out of the holder&apos;s stake on <code>hotkey</code> and locks
                it. The chain takes <code>L</code> TAO and the matching alpha out of the pool and
                pays <code>L</code> to the holder&apos;s free balance. Stake that a lock or a miner
                collateral holds cannot be used.
              </li>
              <li>
                <strong>While it is open.</strong> The locked alpha is not stake and earns no
                emission. Once in each 6-hour window, at a random block, a charge works out the
                interest on <code>L</code>, sells the least collateral that pays it into the pool
                with no swap fee, and burns the TAO from that sale. Interest is never taken from the
                free balance.
              </li>
              <li>
                {/* PENDING-2 */}
                <strong>Close.</strong> <code>close_long(netuid)</code> settles the interest, takes
                exactly <code>L</code> TAO from the holder&apos;s free balance, puts it and the
                lifted alpha back into the pool, and returns the rest of <code>A</code> to the
                holder&apos;s stake on the same hotkey, or on the subnet owner hotkey if the
                original hotkey cannot take it. Without <code>L</code> TAO in the free balance the
                close fails with <code>InsufficientBalance</code>.
              </li>
              <li>
                <strong>End date.</strong> A long may stay open for 50,400 blocks (7 days). At a
                random block of the day after, the chain defaults it. Nothing ends a long before
                then. If neither the original hotkey nor the owner hotkey of the subnet can take the
                collateral back, the end is refused: the long stays open, keeps paying interest, and
                the chain tries again at each charge.
              </li>
              <li>
                <strong>Default.</strong> A long defaults when a charge leaves it no collateral, or
                at its end date. The chain never takes <code>L</code> from the wallet. The pool
                keeps the least collateral whose sale would pay <code>L</code>, and gets the lifted
                alpha back. The rest of <code>A</code> returns to the holder&apos;s stake. The
                holder keeps <code>L</code>. If all the collateral would sell for less than{' '}
                <code>L</code>, the pool keeps all of it and the holder gets none.
              </li>
              <li>
                <strong>Subnet removed.</strong> See{' '}
                <Anchor href='#removal'>Removal of a subnet</Anchor>.
              </li>
            </ol>
            <p>A long does not move the price, so it cannot push its own subnet toward removal.</p>
          </div>
          <div className={layout.prose}>
            <p className={layout.subhead}>Worked example of a long</p>
            <p>
              The same pool: 50,000 TAO and 500,000 alpha, spot price 0.1 TAO. Stakers hold another
              1,400,000 alpha outside the pool, so the subnet has 1,900,000 alpha and the pool holds
              26% of it. The base rate is 18% a year.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Step</th>
                <th>What happens</th>
                <th>Amount</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Open</td>
                <td>
                  The holder borrows <code>L</code> = 100 TAO. The chain takes 100 TAO and 1,000
                  alpha out of the pool.
                </td>
                <td className={layout.number}>+100 TAO</td>
              </tr>
              <tr>
                <td>Cover</td>
                <td>
                  The cover asks for 8,144 alpha. The 1,000 lifted alpha count towards it, and the
                  holder locks the rest.
                </td>
                <td className={layout.number}>
                  A ≥ 7,144 alpha
                  <br />
                  about 714 TAO
                </td>
              </tr>
              <tr>
                <td>Loan-to-value</td>
                <td>100 TAO borrowed against collateral worth about 714 TAO at the spot price.</td>
                <td className={layout.number}>14%</td>
              </tr>
              <tr>
                <td>Interest</td>
                <td>18% a year on 100 TAO, paid by small sales of collateral.</td>
                <td className={layout.number}>
                  0.012 TAO each charge
                  <br />
                  0.35 TAO in 7 days
                </td>
              </tr>
              <tr>
                <td>Close</td>
                <td>
                  The holder repays 100 TAO. About 3.5 alpha went on interest in 7 days. The rest
                  returns to stake.
                </td>
                <td className={layout.number}>about 7,140 alpha back</td>
              </tr>
              <tr>
                <td>No repayment</td>
                <td>
                  At 7 days the long defaults. With the price unchanged the pool keeps about 1,002
                  alpha, the amount whose sale pays 100 TAO. The holder keeps the 100 TAO.
                </td>
                <td className={layout.number}>about 6,138 alpha back</td>
              </tr>
            </tbody>
          </Table>

          <div className={layout.prose}>
            <p className={layout.subhead}>Buying long</p>
            <p>
              <code>
                open_buy_long(netuid, lifted_tao, collateral_alpha, hotkey, min_alpha_out)
              </code>{' '}
              locks alpha and lifts TAO exactly as a long does. The holder does not receive the TAO.
              The same call spends it on alpha from the same pool, with the normal swap fee, and
              locks the alpha it buys together with the holder&apos;s own. The call is refused if
              the purchase returns less than <code>min_alpha_out</code>.
            </p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                The cover applies to the alpha the holder puts up, not to the alpha that was bought.
                The size limit, the interest, the charges and the end date are those of a long, and
                a long and a buying long share their limit and their settings.
              </li>
              <li>
                <code>close_buy_long(netuid)</code> sells locked alpha to put the lifted TAO back
                into the pool, and returns the rest to the holder&apos;s stake. It takes no TAO from
                the holder&apos;s wallet. If the sale of all the locked alpha does not pay the
                lifted TAO, the close is refused with <code>CloseInsolvent</code>.
              </li>
              <li>
                {/* PENDING-2 */}
                At a default or an end date the pool keeps the locked alpha whose sale would pay the
                lifted TAO, and gets the lifted alpha back. The rest goes back to the holder&apos;s
                stake. The holder never held the TAO.
              </li>
            </ul>
            <p className={layout.subhead}>Worked example of a buying long</p>
            <p>
              The same pool and subnet as the long above, with <code>L</code> = 100 TAO and the same
              cover, so the holder locks at least 7,144 alpha of their own.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Step</th>
                <th>What happens</th>
                <th>Amount</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Open</td>
                <td>
                  The chain takes 100 TAO and 1,000 alpha out of the pool, then buys alpha with the
                  100 TAO. The purchase pays 998 alpha and moves the price up by 0.4%. The holder
                  locks it with their own alpha.
                </td>
                <td className={layout.number}>+998 alpha locked</td>
              </tr>
              <tr>
                <td>Close, price unchanged</td>
                <td>
                  The chain sells 998 alpha to put 100 TAO back into the pool. The holder gets back
                  their own alpha, less the interest.
                </td>
                <td className={layout.number}>0 alpha gained</td>
              </tr>
              <tr>
                <td>Close, price 20% higher</td>
                <td>
                  Only 831.5 alpha are needed to pay the 100 TAO. The rest of the bought alpha goes
                  to the holder&apos;s stake.
                </td>
                <td className={layout.number}>+166.5 alpha</td>
              </tr>
              <tr>
                <td>Interest</td>
                <td>18% a year on 100 TAO, paid by small sales of locked alpha.</td>
                <td className={layout.number}>
                  0.012 TAO each charge
                  <br />
                  0.35 TAO in 7 days
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              The gains are before interest, which is about 3 alpha in 7 days at these prices. If
              the price falls, the sale needs more of the locked alpha to pay 100 TAO, and the gain
              becomes a loss of alpha. The most the holder can lose is the locked alpha.
            </p>
          </div>
        </section>

        <section className={styles.section} id='interest'>
          <h2 className={styles.subtitle}>How the interest rate works</h2>
          <div className={layout.prose}>
            <p>
              Shorts, longs and buying longs use one rate rule. The rate has two parts: a{' '}
              <strong>base rate</strong> that depends on the subnet, and a step up with the{' '}
              <strong>utilisation</strong> of the position, which says how close the position is to
              being worth less than it owes.
            </p>
          </div>
          {/* PENDING-3: separate sudo-settable short and long multipliers on root proportion. The formula block, the base-rate paragraphs, the table, the figure and its caption, and the parameter table change. */}
          <Formula>
            {`y     =  2 × root proportion
base  =  min(cap, max(apr, y))
rate  =  min(cap, base × max(1, u))

launch settings:  apr = 18%   cap = 200%   (a year; shorts, longs and buying longs alike)
so:               base = min(200%, max(18%, 2 × root proportion))`}
          </Formula>
          <div className={layout.prose}>
            <p className={layout.subhead}>The base rate</p>
            <p>
              Borrowing must cost more than staking earns, or a borrower could stake what it
              borrowed and keep the difference. So the base rate follows the yield of the
              subnet&apos;s stakers. The chain uses a simple estimate of that yield: <code>y</code>{' '}
              is twice the root proportion of the subnet. The base rate is that estimate, and it is
              never below 18% a year or above 200% a year. Shorts have their own settings of{' '}
              <code>apr</code> and <code>cap</code>, and longs and buying longs share another pair.
              At launch the two pairs are equal. An older setting, <code>yield_margin_bps</code>, is
              kept in storage but ignored.
            </p>
            <p>
              The root proportion is a fraction from 0 to 1. A subnet with little alpha issued
              against the TAO staked on root has a high root proportion, and so a high base rate. Up
              to a root proportion of 9% the base rate is the 18% floor. It reaches the cap only at
              a root proportion of 100%.
            </p>
          </div>
          {/* PENDING-3: redraw this figure and its caption and table (the multiplier of 2 is no longer one number) */}
          <Figure
            src='base-rate-vs-root-proportion.png'
            alt='Line chart of the base rate against the root proportion of the subnet. The rate is flat at 18% a year up to a root proportion of 9%, then rises in a straight line along twice the root proportion to 200% a year at a root proportion of 100%. 136 dots for mainnet subnets lie on the line between 25.56% and 193.94%. Two are named: Lium, subnet 51, root proportion 13.31%, base rate 26.63%; Chutes, subnet 64, root proportion 12.81%, base rate 25.61%.'
            width={1513}
            height={902}
          >
            The base rate against the root proportion, at the launch settings. The dots are the 136
            subnets of mainnet at block 9,688,481, read from chain state with no transaction. They
            would pay between 25.56% and 193.94% a year, with a median of 31.46%. None sits on the
            18% floor, and 29 are at 100% or more. The rate moves as the root proportion moves.
          </Figure>
          <Table>
            <thead>
              <tr>
                <th>Root proportion</th>
                <th>Yield estimate y</th>
                <th>Base rate, a year</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>up to 9%</td>
                <td>up to 18%</td>
                <td className={layout.number}>18% (the floor)</td>
              </tr>
              <tr>
                <td>13.31% (Lium, subnet 51)</td>
                <td>26.63%</td>
                <td className={layout.number}>26.63%</td>
              </tr>
              <tr>
                <td>25%</td>
                <td>50%</td>
                <td className={layout.number}>50%</td>
              </tr>
              <tr>
                <td>50%</td>
                <td>100%</td>
                <td className={layout.number}>100%</td>
              </tr>
              <tr>
                <td>96%</td>
                <td>192%</td>
                <td className={layout.number}>192%</td>
              </tr>
              <tr>
                <td>100%</td>
                <td>200%</td>
                <td className={layout.number}>200% (the cap)</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Utilisation</p>
            <p>
              The utilisation <code>u</code> compares what a position owes with what it holds.
            </p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Short:</strong> <code>u = q × spot ÷ (C + P)</code>, the value of the alpha
                owed against the TAO in custody. At the open it is at most 0.25. It reaches 1 when
                the alpha price is about 4 times the price at the open.
              </li>
              <li>
                <strong>Long and buying long:</strong> <code>u = L ÷ sale(A)</code>, the borrowed
                TAO against what a sale of the collateral into the pool would pay now. In the worked
                example it starts near 0.14. It reaches 1 when the collateral would sell for no more
                than the loan.
              </li>
            </ul>
            <p>
              While <code>u</code> is at or below 1 the position pays the base rate. Above 1 the
              rate grows in a straight line with <code>u</code>, up to the cap. A long whose
              collateral would sell for nothing pays the cap. An overdue short pays the cap.
            </p>
          </div>
          <Figure
            src='rate-vs-utilisation.png'
            alt='Line chart of the rate against utilisation for four base rates: 18%, 26.63%, 50% and 100% a year. Each line is flat at its base rate until the utilisation is 1, then rises in a straight line and stops at the cap of 200% a year. The line of the 18% base rate reaches the cap at a utilisation of 11.1, the 100% line at 2.'
            width={1558}
            height={902}
          >
            The rate against utilisation, for four subnets with different root proportions.
          </Figure>
          <div className={layout.prose}>
            <p className={layout.subhead}>How interest is counted and paid</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                Interest is counted for every block. A year is 2,628,000 blocks. A short pays on the
                value of the alpha it owes at the spot price of each block. A long and a buying long
                pay on <code>L</code>.
              </li>
              <li>
                It is charged once in each window of 1,800 blocks (four times a day), at a random
                block of the window. The chain decides the block from the hash of the block before
                it, so no one can know it ahead of time. It is also settled when a position is
                closed.
              </li>
              <li>
                <strong>Short interest</strong> is taken from <code>C</code> and burned: the TAO
                leaves total issuance. The pool is not touched.
              </li>
              <li>
                <strong>Long and buying long interest</strong> is paid by a sale of collateral into
                the pool, with no swap fee. The TAO from the sale is burned. The sale always counts
                as done, whatever the pool pays for it.
              </li>
              <li>
                A change of a rate setting by root applies in the block of the call, a rise in a
                rate included. There is no delay.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='cover'>
          <h2 className={styles.subtitle}>Cover rules and size limits</h2>
          <div className={layout.prose}>
            <p>
              The cover is what the collateral must reach at the open. It is checked once, at the
              open, and never again. A position that falls below its cover later is not closed for
              that reason.
            </p>
            <p className={layout.subhead}>Cover of a short</p>
          </div>
          <Formula>{`C + P  ≥  4 × max(P, q × spot)`}</Formula>
          <div className={layout.prose}>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                The collateral and the sale proceeds together must be at least 4 times the size of
                the short.
              </li>
              <li>
                The spot price is the price of the pool at the start of the block, before the
                short&apos;s own sale. The sale lowers the price, and the short is held to the price
                it found.
              </li>
              <li>
                In practice the holder locks about 3 TAO of collateral for each TAO of alpha it
                shorts.
              </li>
            </ul>
            <p className={layout.subhead}>Cover of a long and of a buying long: the dump cover</p>
            <p>
              The cover of a long counts alpha. It reads no price, so a pump before the open gains
              nothing. It asks one question: if the borrower never repays, and every other holder
              sells all the alpha of the subnet into the pool, does the pool still end whole?
            </p>
          </div>
          <Formula>
            {`A + lifted alpha  ≥  X × (1 - (1 - l)^(1 / w)) × dump cover  +  h

X   the alpha supply of the subnet at the open: in the pool and outside it
l   the share of the pool TAO that the long borrows: L / pool TAO
w   the weight of alpha in the pool: 0.5 on a 50/50 pool, where the factor is 2l - l^2
h   headroom: the alpha whose sale pays the most interest the long can owe
    (the rate cap for the longest life) on the pool after such a sale of all the alpha`}
          </Formula>
          <div className={layout.prose}>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                The lifted alpha counts towards the cover, because the pool gets it back at a
                default.
              </li>
              <li>
                The less of the subnet&apos;s alpha the pool holds, the more collateral a long
                needs. On a 50/50 pool a small loan needs collateral worth about{' '}
                <code>2 ÷ s − 1</code> times the loan, plus the headroom, where <code>s</code> is
                the pool&apos;s share of the alpha.
              </li>
              <li>
                The cover grows faster than the loan. One long split over many accounts gets no more
                TAO for the same alpha.
              </li>
              <li>
                <code>X</code> is the supply at the open and nothing more. Alpha that the chain
                emits later, and alpha that shorts mint, are not counted.
              </li>
              <li>
                <strong>dump cover</strong> is the setting <code>dump_cover_bps</code>. It starts at
                10,000, which is 100%, and root can set it from 0 to 100,000. It scales only the
                first part. The headroom <code>h</code> is added after, and it is not scaled. At 0
                the whole check is off. Below 100%, a long that is never repaid can leave the pool
                with less TAO than before if the rest of the subnet then sells.
              </li>
              <li>
                The cover and the size limit are checked on two pools: the pool as it was at the
                start of the block, and the pool as it is when the call runs. The open must pass
                both, so a trade made earlier in the same block cannot get a long past either check.
              </li>
              <li>
                A buying long is held to the cover on the alpha the holder puts up. The alpha its
                lifted TAO buys is not counted.
              </li>
            </ul>
          </div>
          <Figure
            src='long-collateral-vs-pool-share.png'
            alt="Two line charts for a long at the 1% lift cap, against the share of the subnet's alpha that is in the pool. Left: the collateral needed as a multiple of the loan falls from about 23 times at a 10% share to about 1 time at a 100% share. Right: the loan-to-value rises from about 4% at a 10% share to 97% at a 100% share. Two mainnet pools are marked: Chutes, subnet 64, where the pool holds 47% of the alpha, at 3.4 times and a loan-to-value of 30%; Lium, subnet 51, where the pool holds 26%, at 7.2 times and 14%."
            width={2009}
            height={934}
          >
            Collateral and loan-to-value of the largest long the 1% cap allows, by the pool&apos;s
            share of the subnet&apos;s alpha. The marks are two mainnet pools at block 9,688,481.
            The values come from a Python model of the dump cover rule, not from the runtime.
          </Figure>
          <Table>
            <thead>
              <tr>
                <th>Pool&apos;s share of the alpha</th>
                <th>Collateral, as a multiple of the loan</th>
                <th>Loan-to-value</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>10%</td>
                <td className={layout.number}>22.6 ×</td>
                <td className={layout.number}>4%</td>
              </tr>
              <tr>
                <td>25%</td>
                <td className={layout.number}>7.6 ×</td>
                <td className={layout.number}>13%</td>
              </tr>
              <tr>
                <td>26.0% (Lium, subnet 51)</td>
                <td className={layout.number}>7.2 ×</td>
                <td className={layout.number}>14%</td>
              </tr>
              <tr>
                <td>47.3% (Chutes, subnet 64)</td>
                <td className={layout.number}>3.4 ×</td>
                <td className={layout.number}>30%</td>
              </tr>
              <tr>
                <td>50%</td>
                <td className={layout.number}>3.1 ×</td>
                <td className={layout.number}>32%</td>
              </tr>
              <tr>
                <td>75%</td>
                <td className={layout.number}>1.7 ×</td>
                <td className={layout.number}>58%</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              The table is for a 50/50 pool at the launch settings, with a loan at the 1% cap. The
              collateral is valued at the spot price. On the Chutes pool that loan is about 1,850
              TAO against collateral worth about 6,250 TAO. On the Lium pool it is about 1,800 TAO
              against about 12,900 TAO. Across the 114 subnets of mainnet where a long can open at
              block 9,688,481, the loan-to-value at the largest loan would run from 5.2% to 49.8%,
              with a median of 23.5%. On the other 22 subnets the pool holds under about 1,010 TAO,
              so 1% of it is below the 10 TAO minimum and no long can open. A short is at most 25%
              on every subnet.
            </p>
            <p className={layout.subhead}>Size limits and who can open</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Shorts:</strong> the sale proceeds of all open shorts of a subnet may be at
                most 1% of its pool TAO, measured at the start of the block. Root can lift the limit
                without bound.
              </li>
              <li>
                <strong>Longs and buying longs:</strong> the lifted TAO of all open longs and buying
                longs of a subnet together may be at most 1% of its pool TAO, measured after the new
                lift. Root can raise it up to 900%, which leaves the pool a tenth.
              </li>
              <li>
                Each limit is shared by all positions it covers on the subnet. One position can fill
                it. Lowering a limit below what is already open closes nothing: it only refuses new
                opens.
              </li>
              <li>
                A coldkey may hold one short, one long and one buying long on a subnet, and 32
                positions in all.
              </li>
              <li>
                No position opens on the root subnet, on a subnet with a stable one-for-one pool, or
                on a subnet that is being removed. A short also needs a subnet whose start call has
                been made. A long or a buying long may open before it.
              </li>
              <li>
                No position opens in the block in which the first switch is turned on. Positions
                open from the next block.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='removal'>
          <h2 className={styles.subtitle}>Removal of a subnet</h2>
          <div className={layout.prose}>
            <p>
              When a subnet is removed, lending settles every open position on it in one call, in
              the block the removal cleanup reaches it. The call pays no stakers itself. What the
              positions owe goes into the subnet&apos;s pot, and the cleanup pays the pot out as it
              does today. No interest is charged at removal, and from the moment the subnet is
              marked for removal no position of it opens or closes (
              <code>DissolutionInProgress</code>). The ranking that picks the subnet to remove does
              not change. The cost of the call is charged in full to the block that runs it.
            </p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Shorts.</strong> Each short pays as if it alone were buying back its alpha,
                at a slow average of the pool price and a slow average of the pool&apos;s alpha.
                That pays at most what the short&apos;s custody holds. The holder gets the rest. A
                lift-funded short also pays back the lifted TAO first. Because each short is priced
                alone, splitting one short over several wallets lowers what the shorts pay in all,
                and the stakers bear the difference through the pot.
              </li>
              <li>
                {/* PENDING-1: Karl point 1 (long repayment at removal simulated with slippage). */}
                <strong>Longs and buying longs.</strong> The collateral counts as ordinary alpha in
                the split of the pot, with the lifted TAO counted back into the pot to work out the
                share. The lifted TAO is deducted from the share as the long&apos;s debt, with no
                interest, and the holder is paid the rest. If the share is less than the lifted TAO,
                the holder gets nothing and keeps the TAO that was lifted; the stakers take the gap.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='parameters'>
          <h2 className={styles.subtitle}>Parameters</h2>
          <div className={layout.prose}>
            <p>
              Every setting is changed by a root call, within the bounds below. A change applies in
              the block of the call. Each setter replaces a whole group at once, and refuses the
              call with <code>InvalidParams</code>, writing nothing, if any field is out of its
              bounds. Read the values in force before you sign (<code>btcli lending params</code>)
              and send the whole group with your change. The first upgrade writes the launch
              settings once. A later upgrade never resets a setting that root has changed.
            </p>
          </div>
          {/* PENDING-3: set_short_params and set_long_params gain a multiplier field each; the stored groups, the call encodings and this table change, and a signer must resend the whole group with the new field. */}
          <Table>
            <thead>
              <tr>
                <th>Setting</th>
                <th>Launch value</th>
                <th>Root bounds</th>
                <th>Set with</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>
                  <code>IsShortingEnabled</code>
                </td>
                <td>off</td>
                <td>on or off</td>
                <td>
                  <code>set_is_shorting_enabled</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>IsLongingEnabled</code>
                </td>
                <td>off</td>
                <td>on or off</td>
                <td>
                  <code>set_is_longing_enabled</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>IsBuyLongingEnabled</code>
                </td>
                <td>off</td>
                <td>on or off</td>
                <td>
                  <code>set_is_buy_longing_enabled</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortFunding</code>
                  <br />
                  how new shorts get their alpha
                </td>
                <td>lifted</td>
                <td>lifted or minted</td>
                <td>
                  <code>set_short_funding</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>cover_bps</code>
                  <br />
                  cover multiple of a short
                </td>
                <td>40,000 (4 times)</td>
                <td>10,000 to 100,000</td>
                <td>
                  <code>set_short_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_short_share_bps</code>
                  <br />
                  limit on the proceeds of the shorts of a subnet
                </td>
                <td>100 (1% of the pool TAO)</td>
                <td>1 to 4,294,967,295 (no practical limit)</td>
                <td>
                  <code>set_short_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_short_duration_blocks</code>
                </td>
                <td>50,400 (7 days)</td>
                <td>7,200 to 4,294,967,295</td>
                <td>
                  <code>set_short_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>dump_cover_bps</code>
                  <br />
                  dump cover of a long and a buying long
                </td>
                <td>10,000 (100%)</td>
                <td>0 to 100,000. 0 turns the check off</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_long_share_bps</code>
                  <br />
                  limit on the lifted TAO of longs and buying longs
                </td>
                <td>100 (1% of the pool TAO)</td>
                <td>1 to 90,000</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_long_duration_blocks</code>
                </td>
                <td>50,400 (7 days)</td>
                <td>7,200 to 4,294,967,295</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>apr_bps</code>
                  <br />
                  base rate of longs and buying longs
                </td>
                <td>1,800 (18%)</td>
                <td>1 to 10,000</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>rate_cap_bps</code>
                  <br />
                  highest rate of longs and buying longs
                </td>
                <td>20,000 (200%)</td>
                <td>
                  <code>apr_bps</code> to 10,000,000
                </td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>min_notional</code>
                  <br />
                  smallest position, all three kinds
                </td>
                <td>10 TAO</td>
                <td>0.1 to 10,000 TAO</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>apr_bps</code>
                  <br />
                  base rate of shorts
                </td>
                <td>1,800 (18%)</td>
                <td>1 to 10,000</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>rate_cap_bps</code>
                  <br />
                  highest rate of shorts
                </td>
                <td>20,000 (200%)</td>
                <td>
                  <code>apr_bps</code> to 10,000,000
                </td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>charge_interval_blocks</code>
                  <br />
                  length of a charge window, all three kinds
                </td>
                <td>1,800 (6 hours)</td>
                <td>1 to 7,200</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>yield_margin_bps</code>
                  <br />
                  kept in storage, ignored
                </td>
                <td>500</td>
                <td>0 to 10,000</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                A limit cut below what is already open closes nothing; it only refuses new opens.
              </li>
              <li>
                A shorter duration brings forward the end of every position whose new end window has
                already started, and the chain ends them all in the next block.
              </li>
              <li>
                Because the dump cover allows for the interest of the whole duration, a very long
                duration makes the cover so large that no long can open while the cover is on.
              </li>
              <li>
                Turning a switch off stops new opens only. Closes, interest, defaults, end dates and
                removal settlement keep working.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='reference'>
          <h2 className={styles.subtitle}>Calls, events, errors and runtime API</h2>
          <div className={layout.prose}>
            <p className={layout.subhead}>Calls</p>
            <p>
              <code>Lending</code> is pallet index 35. Call index 13 is not used. Amounts are in rao
              for TAO and for alpha.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Call</th>
                <th>Index</th>
                <th>Origin</th>
                <th>What it does</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>
                  <code>open_short</code>
                </td>
                <td>0</td>
                <td>signed</td>
                <td>
                  Opens a short on a subnet: lifts or mints <code>q</code> alpha, sells it into the
                  pool for at least <code>min_tao_out</code>, and locks the proceeds with{' '}
                  <code>collateral</code> in custody. Arguments: <code>netuid</code>, <code>q</code>
                  , <code>collateral</code>, <code>min_tao_out</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>close_short</code>
                </td>
                <td>1</td>
                <td>signed</td>
                <td>
                  Closes the whole short: settles interest, buys <code>q</code> back for at most{' '}
                  <code>max_tao_in</code>, refunds the rest of custody. Arguments:{' '}
                  <code>netuid</code>, <code>max_tao_in</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>open_long</code>
                </td>
                <td>2</td>
                <td>signed</td>
                <td>
                  Opens a long: locks <code>collateral_alpha</code> from the stake on{' '}
                  <code>hotkey</code>, lifts <code>lifted_tao</code> and the matching alpha, pays
                  the TAO to the caller. Arguments: <code>netuid</code>, <code>lifted_tao</code>,{' '}
                  <code>collateral_alpha</code>, <code>hotkey</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>close_long</code>
                </td>
                <td>3</td>
                <td>signed</td>
                <td>
                  Closes the whole long: settles interest from the collateral, takes the lifted TAO
                  from the free balance, returns the rest of the collateral to stake. Argument:{' '}
                  <code>netuid</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>open_buy_long</code>
                </td>
                <td>4</td>
                <td>signed</td>
                <td>
                  Opens a buying long: like <code>open_long</code>, but the lifted TAO buys alpha,
                  refused below <code>min_alpha_out</code>, and the caller gets no TAO. Arguments:{' '}
                  <code>netuid</code>, <code>lifted_tao</code>, <code>collateral_alpha</code>,{' '}
                  <code>hotkey</code>, <code>min_alpha_out</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>close_buy_long</code>
                </td>
                <td>5</td>
                <td>signed</td>
                <td>
                  Closes the whole buying long: sells locked alpha to put the lifted TAO back into
                  the pool, returns the rest to stake. Argument: <code>netuid</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>set_is_shorting_enabled</code>
                </td>
                <td>10</td>
                <td>root</td>
                <td>
                  Turns <code>open_short</code> on or off.
                </td>
              </tr>
              <tr>
                <td>
                  <code>set_short_params</code>
                </td>
                <td>11</td>
                <td>root</td>
                <td>Replaces the short settings group at once.</td>
              </tr>
              <tr>
                <td>
                  <code>set_lending_params</code>
                </td>
                <td>12</td>
                <td>root</td>
                <td>
                  Replaces the group of interest and size settings that shorts use, and the smallest
                  position and charge window of all three kinds.
                </td>
              </tr>
              <tr>
                <td>
                  <code>set_is_longing_enabled</code>
                </td>
                <td>14</td>
                <td>root</td>
                <td>
                  Turns <code>open_long</code> on or off.
                </td>
              </tr>
              <tr>
                <td>
                  <code>set_long_params</code>
                </td>
                <td>15</td>
                <td>root</td>
                <td>Replaces the long settings group at once. Longs and buying longs share it.</td>
              </tr>
              <tr>
                <td>
                  <code>set_is_buy_longing_enabled</code>
                </td>
                <td>16</td>
                <td>root</td>
                <td>
                  Turns <code>open_buy_long</code> on or off.
                </td>
              </tr>
              <tr>
                <td>
                  <code>set_short_funding</code>
                </td>
                <td>17</td>
                <td>root</td>
                <td>
                  Chooses how new shorts get their alpha: lifted out of the pool, or minted. Open
                  shorts keep their kind.
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Events</p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Event</th>
                <th>When</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>
                  <code>IsShortingEnabledSet, IsLongingEnabledSet, IsBuyLongingEnabledSet</code>
                </td>
                <td>Root turned a switch on or off.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortParamsSet, LongParamsSet, LendingParamsSet</code>
                </td>
                <td>Root replaced a settings group. Carries the old and the new group.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortFundingSet</code>
                </td>
                <td>Root chose how new shorts are funded.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortLifted</code>
                </td>
                <td>
                  A lift-funded short opened: <code>lifted_alpha</code> and <code>lifted_tao</code>{' '}
                  left the pool. Comes before <code>PositionOpened</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>PositionOpened</code>
                </td>
                <td>
                  A short opened: <code>q</code> alpha was sold for <code>proceeds</code>, and{' '}
                  <code>collateral</code> was locked with them.
                </td>
              </tr>
              <tr>
                <td>
                  <code>PositionClosed</code>
                </td>
                <td>
                  A short was closed by its holder: <code>alpha</code> was bought back for{' '}
                  <code>cost</code>, and <code>refund</code> went to the holder.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortLiftReturned</code>
                </td>
                <td>
                  A lift-funded short ended by a close, an end, a default or a removal:{' '}
                  <code>lifted_tao</code> went back to the pool, with the bought-back alpha. At a
                  removal the TAO went into the pot and no alpha moved.
                </td>
              </tr>
              <tr>
                <td>
                  <code>InterestCharged</code>
                </td>
                <td>
                  Interest was charged from a short&apos;s collateral and burned. The pool was not
                  touched. Carries <code>rate_bps</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortDefaulted</code>
                </td>
                <td>
                  A charge left a short with no collateral and interest still due. Carries what the
                  proceeds bought, what went to the pool and the residual alpha.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortSqueezeBurned</code>
                </td>
                <td>
                  The chain closed a short at its end and burned the TAO the pool would have gained
                  beyond what the short took out. Comes before <code>ShortExpired</code>, and only
                  when the amount is above zero.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortExpired</code>
                </td>
                <td>
                  The chain closed a short in full at its end date, at that block or at a later try.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortOverdue</code>
                </td>
                <td>
                  The chain could not close a short at its end date. It stays open and pays the cap
                  rate.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortSettledOnDissolution</code>
                </td>
                <td>
                  A short was settled when its subnet was removed: <code>paid</code> went into the
                  pot and <code>refund</code> to the holder.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongOpened</code>
                </td>
                <td>
                  A long opened: the lift left the pool, the TAO was paid to the holder and{' '}
                  <code>collateral</code> alpha left the stake.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongClosed</code>
                </td>
                <td>
                  A long was closed by its holder. Carries the interest burned and the collateral
                  returned.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongInterestCharged</code>
                </td>
                <td>
                  Interest of a long or a buying long was charged: <code>alpha_sold</code> went into
                  the pool, and <code>burned</code> TAO was burned.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongDefaulted, LongExpired</code>
                </td>
                <td>
                  A long defaulted at a charge, or at its end date. Carries the alpha the pool kept
                  and the alpha refunded.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongSettledOnDissolution</code>
                </td>
                <td>A long or a buying long was settled when its subnet was removed.</td>
              </tr>
              <tr>
                <td>
                  <code>BuyLongOpened</code>
                </td>
                <td>
                  A buying long opened. <code>collateral_locked</code> is the holder&apos;s alpha
                  plus the alpha the lifted TAO bought.
                </td>
              </tr>
              <tr>
                <td>
                  <code>BuyLongClosed</code>
                </td>
                <td>A buying long was closed by its holder.</td>
              </tr>
              <tr>
                <td>
                  <code>BuyLongDefaulted, BuyLongExpired</code>
                </td>
                <td>A buying long defaulted at a charge, or at its end date.</td>
              </tr>
              <tr>
                <td>
                  <code>CollateralReturnedToOwnerHotkey</code>
                </td>
                <td>
                  A long of either kind ended and its collateral went to the stake on the owner
                  hotkey of the subnet, because the hotkey of the open could not take it.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CollateralReturnRefused</code>
                </td>
                <td>
                  The end of a long was refused because neither hotkey could take the collateral
                  back. The long stays open and the chain tries again.
                </td>
              </tr>
              <tr>
                <td>
                  <code>PositionRekeyed</code>
                </td>
                <td>A coldkey swap moved a position to the new coldkey.</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Errors</p>
            <p>
              The pallet has 22 errors. <code>SubtensorModule</code> gains two more.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Error</th>
                <th>Meaning</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>
                  <code>ShortingDisabled, LongingDisabled, BuyLongingDisabled</code>
                </td>
                <td>
                  The switch of that kind is off, or the first switch was turned on in this block.
                </td>
              </tr>
              <tr>
                <td>
                  <code>DissolutionInProgress</code>
                </td>
                <td>The subnet is being removed. None of its positions opens or closes.</td>
              </tr>
              <tr>
                <td>
                  <code>SubnetNotInEmission</code>
                </td>
                <td>
                  A short on the root subnet or before the start call, or a long on the root subnet.
                </td>
              </tr>
              <tr>
                <td>
                  <code>StableSubnetNotAllowed</code>
                </td>
                <td>A stable one-for-one subnet cannot open any position.</td>
              </tr>
              <tr>
                <td>
                  <code>PositionExists</code>
                </td>
                <td>The caller already has a position of this kind on this subnet.</td>
              </tr>
              <tr>
                <td>
                  <code>TooManyPositions</code>
                </td>
                <td>The caller already holds the most positions one coldkey may hold.</td>
              </tr>
              <tr>
                <td>
                  <code>NoPosition</code>
                </td>
                <td>The caller has no position of this kind on this subnet.</td>
              </tr>
              <tr>
                <td>
                  <code>InvalidAmount</code>
                </td>
                <td>An amount is zero, or a lift would leave the pool without TAO or alpha.</td>
              </tr>
              <tr>
                <td>
                  <code>AlphaSupplyCap</code>
                </td>
                <td>A minted short would take the alpha supply of the subnet past 21,000,000.</td>
              </tr>
              <tr>
                <td>
                  <code>SlippageExceeded</code>
                </td>
                <td>
                  The trade is worse than the caller&apos;s bound, or the buy-back cannot be made at
                  any price.
                </td>
              </tr>
              <tr>
                <td>
                  <code>BelowMinNotional</code>
                </td>
                <td>The position is below the smallest size.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortInterestCapExceeded</code>
                </td>
                <td>The proceeds of the subnet&apos;s shorts would pass the short limit.</td>
              </tr>
              <tr>
                <td>
                  <code>LongInterestCapExceeded</code>
                </td>
                <td>
                  The lifted TAO of the subnet&apos;s longs and buying longs would pass the long
                  limit, on either pool.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CoverageNotMet</code>
                </td>
                <td>
                  The cover is not met: for a short, collateral and proceeds below the cover; for a
                  long, collateral and lifted alpha below the dump cover, on either pool.
                </td>
              </tr>
              <tr>
                <td>
                  <code>InsufficientBalance</code>
                </td>
                <td>
                  The caller cannot pay the TAO and keep its account alive: a short&apos;s
                  collateral, or the lifted TAO a long&apos;s close repays.
                </td>
              </tr>
              <tr>
                <td>
                  <code>InsufficientStake</code>
                </td>
                <td>
                  The caller has not that much free stake on the hotkey. Stake that a lock or a
                  miner collateral holds does not count.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CloseInsolvent</code>
                </td>
                <td>
                  A short&apos;s proceeds and collateral cannot pay the buy-back, or a buying
                  long&apos;s locked alpha cannot pay the lifted TAO. Nothing changes.
                </td>
              </tr>
              <tr>
                <td>
                  <code>BuyBackUnderfilled</code>
                </td>
                <td>
                  The buy-back paid its cost but returned less alpha than the short owes. The close
                  is refused and nothing is kept.
                </td>
              </tr>
              <tr>
                <td>
                  <code>InvalidParams</code>
                </td>
                <td>A setting is outside its bounds. Nothing was written.</td>
              </tr>
              <tr>
                <td>
                  <code>Overflow</code>
                </td>
                <td>An amount does not fit. The operation is refused.</td>
              </tr>
              <tr>
                <td>
                  <code>ColdkeySwapDestinationHasLendingPositions</code>
                </td>
                <td>The destination coldkey of a coldkey swap holds a lending position.</td>
              </tr>
              <tr>
                <td>
                  <code>LendingSwapNotFilled</code>
                </td>
                <td>
                  A swap leg of a lending trade was filled only in part: the pool hit its price
                  limit before it took the whole amount.
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Runtime API</p>
            <p>
              <code>LendingRuntimeApi</code> is new. A quote shows the cover an open needs and the
              cost of a close before you sign.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Method</th>
                <th>Returns</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>
                  <code>params</code>
                </td>
                <td>The short switch, the short group and the interest and size group.</td>
              </tr>
              <tr>
                <td>
                  <code>long_params</code>
                </td>
                <td>The two long switches and the long group.</td>
              </tr>
              <tr>
                <td>
                  <code>market</code>
                </td>
                <td>
                  One subnet as lending sees it: pool, spot price, room left under each limit, both
                  base rates, and whether it is being removed.
                </td>
              </tr>
              <tr>
                <td>
                  <code>position, positions_of</code>
                </td>
                <td>
                  A holder&apos;s short on a subnet, or all of its shorts, with custody, rate and
                  end window.
                </td>
              </tr>
              <tr>
                <td>
                  <code>long_position, longs_of</code>
                </td>
                <td>
                  A holder&apos;s long on a subnet, or all of its longs, with the sale value of the
                  collateral, rate and end window.
                </td>
              </tr>
              <tr>
                <td>
                  <code>buy_long_position, buy_longs_of</code>
                </td>
                <td>The same for buying longs.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_open_short</code>
                </td>
                <td>The proceeds, size, cover and least collateral of an open, before you sign.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_close_short</code>
                </td>
                <td>The interest, the cost and the refund of a close now.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_open_long</code>
                </td>
                <td>The alpha the lift takes and the alpha the cover asks for.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_close_long</code>
                </td>
                <td>
                  The interest, the collateral sold for it, the lift repaid and the collateral
                  returned.
                </td>
              </tr>
              <tr>
                <td>
                  <code>quote_open_buy_long</code>
                </td>
                <td>As for a long, plus the alpha the lifted TAO would buy.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_close_buy_long</code>
                </td>
                <td>
                  The interest, the alpha sold for it and for the lift, and the alpha returned.
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Storage</p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Item</th>
                <th>Holds</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>
                  <code>IsShortingEnabled, IsLongingEnabled, IsBuyLongingEnabled</code>
                </td>
                <td>The three switches.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortFunding</code>
                </td>
                <td>How new shorts are funded.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortParamsStore, LongParamsStore, LendingParamsStore</code>
                </td>
                <td>The three settings groups.</td>
              </tr>
              <tr>
                <td>
                  <code>Positions, LongPositions, BuyLongPositions</code>
                </td>
                <td>The open positions of each kind, by subnet and holder.</td>
              </tr>
              <tr>
                <td>
                  <code>HolderPositions, TotalPositions</code>
                </td>
                <td>The positions of each holder, and their total.</td>
              </tr>
              <tr>
                <td>
                  <code>SyntheticOutstanding, ResidualAlpha</code>
                </td>
                <td>Alpha that open shorts owe, and minted alpha that was not bought back.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortProceedsTotal, LongLiftTotal, LongCollateralTotal</code>
                </td>
                <td>
                  Per subnet: the proceeds of its shorts, the lifted TAO of its longs, and their
                  locked alpha.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortSettlePrice, ShortSettleAlpha</code>
                </td>
                <td>The slow averages that the settlement of a removed subnet reads.</td>
              </tr>
              <tr>
                <td>
                  <code>DebtIndexes, BlockStartPools, Schedule</code>
                </td>
                <td>
                  Running sums of interest, the pool as it was at the start of the block, and the
                  charge and end schedule.
                </td>
              </tr>
            </tbody>
          </Table>
        </section>

        <section className={styles.section} id='sdk'>
          <h2 className={styles.subtitle}>Python SDK and btcli</h2>
          <div className={layout.prose}>
            <p>
              <strong>Python SDK {SDK_VERSION}</strong> carries the generated bindings for runtime
              spec 503 and adds a command group, <code>btcli lending</code>, and the matching
              intents and reads. <code>short</code>, <code>borrow</code> and <code>long</code> each
              have <code>open</code> and <code>close</code>. <code>borrow</code> is the long of this
              page, and <code>long</code> is the buying long. Every open and close shows what will
              happen, with units, fees and the signing key, and asks before it signs. The lending
              commands need a chain that runs V503, so install the SDK after V503 is active on the
              target network.
            </p>
          </div>
          <Code
            language='bash'
            code={`uv pip install "bittensor==${SDK_VERSION}"

# The lending market of a subnet, and the settings in force
btcli lending market --netuid 64
btcli lending params

# Short 5,000 alpha, then close the short
btcli lending short open --netuid 64 --alpha 5000 --dry-run
btcli lending short open --netuid 64 --alpha 5000
btcli lending short close --netuid 64

# Borrow 100 TAO against alpha staked on a hotkey, then repay
btcli lending borrow open --netuid 64 --tao 100 --hotkey HOTKEY
btcli lending borrow close --netuid 64

# Buy alpha with 100 borrowed TAO, then close
btcli lending long open --netuid 64 --tao 100 --hotkey HOTKEY
btcli lending long close --netuid 64

# Every position of the coldkey, and what a close would do now
btcli lending positions
btcli lending show --netuid 64`}
          />
          <div className={layout.prose}>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <code>market</code>, <code>params</code>, <code>positions</code> and{' '}
                <code>show</code> read the chain. <code>--dry-run</code> shows the review without a
                signature.
              </li>
              <li>
                A command names the size and fills in the collateral from the chain&apos;s own
                quote, with a 5% cushion unless you set <code>--rate-tolerance</code> or{' '}
                <code>--collateral</code>.
              </li>
              <li>
                A refused lending call prints a stable code such as <code>LEND-E003</code>, what
                happened, why, and the command to run next. <code>btcli explain LEND-E003</code>{' '}
                shows it again.
              </li>
              <li>
                {/* PENDING-3: the root setters set-short-params and set-long-params gain a multiplier option each. */}
                The root setters are in the same group: <code>set-shorting-enabled</code>,{' '}
                <code>set-longing-enabled</code>, <code>set-buy-longing-enabled</code>,{' '}
                <code>set-short-funding</code>, <code>set-short-params</code>,{' '}
                <code>set-long-params</code> and <code>set-lending-params</code>. A setting you
                leave out keeps its value.
              </li>
              <li>
                In Python the intents are <code>OpenShort</code>, <code>CloseShort</code>,{' '}
                <code>OpenLong</code>, <code>CloseLong</code>, <code>OpenBuyLong</code> and{' '}
                <code>CloseBuyLong</code>, and a <code>Lending</code> read namespace gives the same
                reads as the queries{' '}
                <DocLink href='/docs/query/lending-market'>lending-market</DocLink> and{' '}
                <DocLink href='/docs/query/lending-params'>lending-params</DocLink>, the positions
                and the six quotes.
              </li>
              <li>
                <code>bittensor-core</code> {CORE_VERSION} is the paired release of the SDK. It adds
                no native code for lending.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='upgrade'>
          <h2 className={styles.subtitle}>Migration and upgrade notes</h2>
          <Table>
            <thead>
              <tr>
                <th>Area</th>
                <th>What changes in V503</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Versions</td>
                <td>
                  The runtime <code>spec_version</code> goes from 502 to <strong>503</strong>. The{' '}
                  <code>transaction_version</code> stays at <strong>3</strong>.
                </td>
              </tr>
              <tr>
                <td>New pallet</td>
                <td>
                  <code>Lending</code> at pallet index 35. No existing pallet index or call index
                  moves.
                </td>
              </tr>
              <tr>
                <td>Storage migration</td>
                <td>
                  None for existing storage. The first upgrade writes the launch settings of
                  lending, sets the three switches to off and sets the funding of new shorts to
                  lifted. It writes only what is not stored yet, so a later upgrade never resets a
                  setting that root has changed, and a second run changes nothing.
                </td>
              </tr>
              <tr>
                <td>Emission and removal ranking</td>
                <td>
                  Not changed. Lending writes no price that emission or the ranking of subnets for
                  removal reads. Only a minted short, an option that root must switch on, adds to
                  the alpha supply of a subnet.
                </td>
              </tr>
              <tr>
                <td>Coldkey swap</td>
                <td>
                  A swap moves every lending position of the old coldkey to the new one. A swap is
                  refused when the new coldkey holds any open position, whatever the old one holds.
                  It is refused when the destination is named (<code>announce_coldkey_swap_v2</code>
                  ) and again when the swap is carried out, where nothing moves. A legacy
                  announcement that names its destination by a hash is refused when it is carried
                  out. The new error is <code>ColdkeySwapDestinationHasLendingPositions</code>.
                </td>
              </tr>
              <tr>
                <td>Hotkey swap</td>
                <td>
                  A long does not follow a swap of its hotkey. The old hotkey stays on the
                  holder&apos;s list of staking hotkeys while a long uses it. It leaves the list
                  once the long has ended and no stake of the holder is left on it.
                </td>
              </tr>
              <tr>
                <td>Subnet removal</td>
                <td>
                  The cleanup of a removed subnet settles every position of the subnet in one step,
                  before it pays the stakers. From the moment a subnet is marked for removal, its
                  positions can neither open nor close.
                </td>
              </tr>
              <tr>
                <td>Proxies</td>
                <td>
                  The <code>NonTransfer</code>, <code>NonFungible</code> and{' '}
                  <code>NonCritical</code> proxy types cannot make lending calls. There is no new
                  proxy type.
                </td>
              </tr>
              <tr>
                <td>Block weight</td>
                <td>
                  Lending works in <code>on_initialize</code>. There is no limit on how many
                  positions it handles in one block: every position that is due in a block is
                  handled in that block, and the weight of the block follows the positions that
                  fire.
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>What to do</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Node operators:</strong> upgrade as for any runtime upgrade. There is no new
                node flag.
              </li>
              <li>
                <strong>Wallets, explorers and indexers:</strong> refresh the runtime metadata at
                activation. Decode the new <code>Lending</code> events and calls. Rebuild any
                signing payload that was prepared under an older runtime. See the{' '}
                <DocLink href='/releases/v502-upgrade'>V502 release notes</DocLink> for the previous
                runtime.
              </li>
              <li>
                <strong>Stakers and subnet owners:</strong> nothing changes until root turns a kind
                on. Read the <Anchor href='#risks'>risks</Anchor> below.
              </li>
              <li>
                <strong>Sudo signers:</strong> lending starts with{' '}
                <code>set_is_shorting_enabled(true)</code>,{' '}
                <code>set_is_longing_enabled(true)</code> or{' '}
                <code>set_is_buy_longing_enabled(true)</code>. The three switches are independent.
                Read the settings in force before you change any group, because each setter replaces
                the whole group. Regenerate and review pending root proposals after the upgrade.
              </li>
              <li>
                <strong>Python users:</strong> install <code>bittensor</code> {SDK_VERSION} for the
                lending commands and for the bindings of this runtime.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='risks'>
          <h2 className={styles.subtitle}>Risks</h2>
          <Note title='Read this before you open a position'>
            <p>
              A lending position can lose all of its collateral. The chain does not warn before a
              default, and it does not ask for more collateral: there is no top-up.
            </p>
          </Note>
          <div className={layout.prose}>
            <p className={layout.subhead}>For the holder of a short</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>A rising price can lock the short.</strong> If the buy-back costs more than
                the proceeds and the collateral, the close is refused. The short then pays interest
                until the price comes back or the collateral is gone.
              </li>
              <li>
                <strong>A default pays nothing back.</strong> When the collateral runs out, the
                proceeds buy back what they can, and all TAO that is left goes into the pool. This
                is so even when the short is in profit. Close a short before its collateral runs
                out.
              </li>
              <li>
                <strong>The end date has no price limit.</strong> At 7 days the chain buys the alpha
                back at the price of that block. Close the short yourself, with your own limit,
                before it ends. A short that cannot be closed at its end date pays the highest rate
                from then on.
              </li>
              <li>
                <strong>The rate can rise.</strong> It follows the root proportion of the subnet and
                the price, and root can change the rate settings at once.
              </li>
            </ul>
            <p className={layout.subhead}>For the holder of a long or a buying long</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>A long that is not repaid within 7 days defaults.</strong> The pool keeps
                the collateral whose sale would pay the loan. At a lower price that is more alpha,
                and it can be all of it.
              </li>
              <li>
                <strong>Interest sells collateral at the pool price.</strong> When the alpha price
                falls, each charge sells more alpha, and the rate rises towards the cap as the
                collateral comes close to the value of the loan.
              </li>
              <li>
                <strong>A pool that cannot take a sale takes the collateral.</strong> If the
                collateral would sell for nothing at a charge or at a close, all of it goes into the
                pool.
              </li>
              <li>
                <strong>An end can be held back.</strong> If no hotkey can take the collateral back
                to a stake you can use, the end of the long is refused and the long keeps paying
                interest.
              </li>
              <li>
                <strong>Locked collateral earns no emission</strong>, and the cover is high where
                the pool holds a small share of the alpha.
              </li>
              <li>
                <strong>A buying long can lose its locked alpha.</strong> Its gain is in alpha, and
                if the price falls the sale that repays the lift needs more of the locked alpha.
              </li>
            </ul>
            <p className={layout.subhead}>For stakers and subnet owners</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Shorts thin the pool and lower the price.</strong> A short takes alpha and
                TAO out of the pool and sells the alpha, which lowers the price. The limit holds the
                proceeds of all shorts of a subnet to 1% of its pool TAO at launch, which is a price
                move of about 2%. A minted short, which root must switch on, adds alpha to the
                supply instead, and alpha that a defaulted minted short did not buy back stays in
                the supply.
              </li>
              <li>
                <strong>A short can gain from a removal.</strong> Shorts are settled at slow
                averages of the price and of the alpha of a removed subnet, each one alone, and what
                they pay goes into the pot of its stakers. Splitting a short over many wallets
                lowers the total, and the stakers bear it.
              </li>
              <li>
                <strong>Longs make the pool thinner.</strong> While a long is open the pool holds
                less TAO and less alpha, so a trade of a given size moves the price more. A long
                that is never repaid leaves alpha in the pool in place of the TAO.
              </li>
              <li>
                <strong>The cover of a long has limits.</strong> It counts the alpha that exists at
                the open. Alpha that is emitted later, or minted by shorts, is not covered.
              </li>
              <li>
                <strong>Trades around charges and ends.</strong> Charges and ends run at a random
                block of their window, decided from the hash of the block before, at the pool price
                of that block. No one can know the block ahead of time, but a trade in the same
                block can still move the price it uses.
              </li>
            </ul>
            <p className={layout.subhead}>For the network</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>The settlement of a removed subnet is one step.</strong> Its weight grows
                with the number of positions on that subnet and has no hard limit. Root should weigh
                this before it raises a limit or lowers the smallest position.
              </li>
              <li>
                <strong>Lending work in a block has no limit.</strong> Every position that is due is
                handled in its block.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='further-reading'>
          <h2 className={styles.subtitle}>Further reading</h2>
          <div className={layout.prose}>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <DocLink href='/docs/lending/SPEC-v2.3'>The specification of shorts</DocLink>: every
                rule, the invariants and the list of decisions. It is also on{' '}
                <DocLink href={`${GITHUB_SPECS}/SPEC-v2.3.md`}>GitHub</DocLink>.
              </li>
              <li>
                <DocLink href='/docs/lending/SPEC-longs'>The specification of longs</DocLink>: the
                dump cover, its reasoning and its limits, and buying longs. It is also on{' '}
                <DocLink href={`${GITHUB_SPECS}/SPEC-longs.md`}>GitHub</DocLink>.
              </li>
              <li>
                Transaction guides: <DocLink href='/docs/tx/open-short'>open-short</DocLink>,{' '}
                <DocLink href='/docs/tx/close-short'>close-short</DocLink>,{' '}
                <DocLink href='/docs/tx/open-long'>open-long</DocLink>,{' '}
                <DocLink href='/docs/tx/close-long'>close-long</DocLink>,{' '}
                <DocLink href='/docs/tx/open-buy-long'>open-buy-long</DocLink> and{' '}
                <DocLink href='/docs/tx/close-buy-long'>close-buy-long</DocLink>.
              </li>
              <li>
                Queries: <DocLink href='/docs/query/lending-market'>lending-market</DocLink>,{' '}
                <DocLink href='/docs/query/lending-params'>lending-params</DocLink>,{' '}
                <DocLink href='/docs/query/quote-open-short'>quote-open-short</DocLink>,{' '}
                <DocLink href='/docs/query/quote-open-long'>quote-open-long</DocLink> and{' '}
                <DocLink href='/docs/query/quote-open-buy-long'>quote-open-buy-long</DocLink>.
              </li>
            </ul>
          </div>
        </section>
      </FadeInWrapper>
    </Suspense>
  );
}
