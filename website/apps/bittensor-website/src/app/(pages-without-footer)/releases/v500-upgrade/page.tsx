import {Code} from '@/app/components/Code/Code';
import {Link} from '@raofoundation/ui';
import type {Metadata} from 'next';
import styles from '../v436-upgrade/page.module.css';
import layout from './page.module.css';

export const metadata: Metadata = {
  title: 'The V500 Upgrade: Lending on Subnet Alpha, Shorts and Longs',
  description:
    'V500 adds the Lending pallet: shorts and longs on the alpha of a subnet, each off until ' +
    'root turns it on. This page explains both in plain words with worked examples, the ' +
    'interest rate, the cover rules, every parameter, the calls, events and runtime API, the ' +
    'upgrade notes and the risks. Python SDK 11.3.10 adds btcli lending.',
  alternates: {canonical: '/releases/v500-upgrade'},
};

const IMAGES = '/images/content/v500-lending';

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
    <div className={`${styles.page_container} ${layout.page}`}>
        <section className={styles.title_section}>
          <h1 className={styles.paper_title}>The V500 Upgrade</h1>
          <p className={styles.subtitle} style={{fontSize: '10px'}}>
            Lending on subnet alpha: shorts and longs · Runtime spec 500 · Python SDK 11.3.10
          </p>
        </section>

        <section className={styles.section} id='overview'>
          <h2 className={styles.subtitle}>Overview</h2>
          <div className={layout.prose}>
            <p>
              V500 adds <strong>lending</strong> to the pools of subnets. A new pallet,{' '}
              <code>Lending</code>, lets an account open two kinds of position on the alpha of a
              subnet:
            </p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                A <strong>short</strong> is a bet that the alpha price of a subnet falls. The chain
                mints alpha and sells it into the subnet pool. The holder locks TAO as collateral
                and owes the alpha back.
              </li>
              <li>
                A <strong>long</strong> is a TAO loan from the subnet pool against alpha collateral.
                A holder of alpha, for example a subnet team, gets TAO without a sale of alpha, and
                the open does not move the price.
              </li>
            </ul>
            <p>
              Both kinds pay interest and have a fixed collateral with no top-up. At launch a position
              ends after at most 7 days. That longest life is a root setting, and root can change
              it. The upgrade adds no price average. It does not change emission, and it does not
              change which subnet is deregistered first.
            </p>
          </div>
          <Note title='Both sides start switched off'>
            <p>
              Shorting and longing each have their own root switch, and <strong>both are off</strong>{' '}
              when the upgrade activates. No position can open until a root call turns its side on.
              A switch stops new opens only: positions that are open still close, pay interest,
              expire and settle. This page announces no activation date.
            </p>
          </Note>
          <Table>
            <thead>
              <tr>
                <th></th>
                <th>Short</th>
                <th>Long</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>What the holder gets</td>
                <td>A gain when the alpha price falls</td>
                <td>TAO in the free balance, to use or withdraw</td>
              </tr>
              <tr>
                <td>What the chain does at the open</td>
                <td>Mints alpha and sells it into the pool</td>
                <td>Takes TAO and alpha out of the pool in the pool&apos;s own ratio</td>
              </tr>
              <tr>
                <td>Collateral</td>
                <td>TAO, locked with the TAO from the sale</td>
                <td>Alpha, taken from the holder&apos;s stake on a hotkey</td>
              </tr>
              <tr>
                <td>Interest is paid from</td>
                <td>The TAO collateral. It buys alpha, and that alpha is burned</td>
                <td>The alpha collateral. The chain sells a little of it and burns the TAO</td>
              </tr>
              <tr>
                <td>Size limit on a subnet</td>
                <td>Sale proceeds of all shorts: at most 1% of the pool TAO</td>
                <td>Borrowed TAO of all longs: at most 1% of the pool TAO</td>
              </tr>
              <tr>
                <td>Smallest position</td>
                <td>10 TAO of alpha at the spot price</td>
                <td>10 TAO</td>
              </tr>
              <tr>
                <td>Longest life</td>
                <td>7 days at launch. The chain closes it at a random block of day 8</td>
                <td>7 days at launch. It defaults at a random block of day 8</td>
              </tr>
              <tr>
                <td>Calls</td>
                <td>
                  <code>open_short</code>, <code>close_short</code>
                </td>
                <td>
                  <code>open_long</code>, <code>close_long</code>
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>On this page</p>
            <ul className={layout.contents}>
              <li>
                <Anchor href='#lifecycle'>The life of a position</Anchor>
              </li>
              <li>
                <Anchor href='#shorts'>Shorts, with a worked example</Anchor>
              </li>
              <li>
                <Anchor href='#longs'>Longs, with a worked example</Anchor>
              </li>
              <li>
                <Anchor href='#interest'>How the interest rate works</Anchor>
              </li>
              <li>
                <Anchor href='#cover'>Cover rules and size limits</Anchor>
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
              pays interest at check-ups, once in every 6 hours at a random block, until it ends.
              Each kind has a small number of
              ways to end, and each way retires the position in full. There is no partial close, no
              increase, no top-up and no withdrawal of collateral.
            </p>
          </div>
          <Figure
            src='position-lifecycle.png'
            alt='Two rows. Short: open_short mints alpha, sells it and locks the proceeds with the collateral; while the short is open a check-up every 6 hours takes interest from the collateral; the short ends by a close by the holder, by an expiry after 7 days, by a default, or when the subnet is dissolved. Long: open_long locks alpha and pays borrowed TAO to the holder; while the long is open a check-up every 6 hours sells a little collateral; the long ends by a close by the holder, by a default or expiry after 7 days, or when the subnet is dissolved.'
            width={1819}
            height={1531}
          >
            The life of a short (top) and of a long (bottom), with the launch values.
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
                <td>
                  <code>q</code>, <code>P</code>, <code>C</code>
                </td>
                <td>
                  Of a short: the alpha it minted and owes, the TAO its sale paid (the proceeds),
                  and its TAO collateral.
                </td>
              </tr>
              <tr>
                <td>Custody</td>
                <td>
                  The account that holds <code>P</code> and <code>C</code> of one short. Every
                  payment of a short comes out of it.
                </td>
              </tr>
              <tr>
                <td>
                  <code>L</code>, <code>A</code>
                </td>
                <td>Of a long: the TAO it borrowed, and its alpha collateral.</td>
              </tr>
              <tr>
                <td>Lift</td>
                <td>
                  The TAO and the alpha that the open of a long takes out of the pool. Both leave in
                  the pool&apos;s own ratio, so the price stays where it is.
                </td>
              </tr>
              <tr>
                <td>Check-up</td>
                <td>
                  The interest charge of a position. The chain&apos;s blocks are cut into windows of
                  1,800 blocks (6 hours). A position has one check-up in each window, at a random
                  block that the hash of the block before decides. No one knows the block ahead
                  of time.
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
                  A number from 0 to 1 that the chain already computes for each subnet: the weight
                  of TAO staked on root against the alpha of the subnet. The interest rate reads it.
                </td>
              </tr>
            </tbody>
          </Table>
        </section>

        <section className={styles.section} id='shorts'>
          <h2 className={styles.subtitle}>Shorts</h2>
          <div className={layout.prose}>
            <p>
              A short sells alpha that it does not have. The chain creates that alpha, sells it at
              the price of today, and keeps the TAO from the sale locked. Later the short buys the
              same amount of alpha back. If the price fell, the buy-back costs less than the sale
              paid, and the holder keeps the difference.
            </p>
            <ol className={`${styles.list} ${layout.ordered}`}>
              <li>
                <strong>Open.</strong> <code>open_short(netuid, q, collateral, min_tao_out)</code>{' '}
                mints <code>q</code> alpha and sells it into the pool with the normal swap, fee
                included. The sale pays <code>P</code> TAO. The chain locks <code>P</code> and the
                holder&apos;s collateral <code>C</code> in the custody account of the position. The
                open fails if the sale would pay less than <code>min_tao_out</code>.
              </li>
              <li>
                <strong>While it is open.</strong> Once in every 6 hours, at a random block, a
                check-up takes interest from <code>C</code>: all that is owed since the check-up
                before. The interest buys alpha from the pool, and that alpha is burned.
                This does not lower <code>q</code>: the short still owes all of it.{' '}
                <code>C</code> only falls.
              </li>
              <li>
                <strong>Close.</strong> <code>close_short(netuid, max_tao_in)</code> buys exactly{' '}
                <code>q</code> back from the pool, burns it, and pays what is left of{' '}
                <code>P + C</code> to the holder. The close is paid from custody only. It never
                takes TAO from the free balance. If the buy-back costs more than{' '}
                <code>P + C</code>, the close is refused with <code>CloseInsolvent</code> and
                changes nothing.
              </li>
              <li>
                <strong>The end by the chain.</strong> Nothing ends a short in its first 50,400
                blocks (7 days). In the day after, at a random block that no one knows ahead of
                time, the chain makes the same full close, with no price limit. The short is
                always closed, or overdue, by the end of day 8. If <code>P + C</code> cannot pay
                for all of <code>q</code>, the short stays open and is <strong>overdue</strong>:
                it pays the highest rate, and the chain tries the full close again at every
                check-up.
              </li>
              <li>
                <strong>Default.</strong> A short defaults only when a check-up leaves{' '}
                <code>C</code> at zero with interest still due. A move of the price alone never
                defaults a short. At a default, <code>P</code> buys back as much of <code>q</code>{' '}
                as it can, and that alpha is burned. Alpha it cannot buy back stays in the supply
                of the subnet as residual alpha. TAO the buy-back does not spend goes into the
                pool. <strong>A default pays nothing back to the holder.</strong>
              </li>
              <li>
                <strong>Subnet dissolved.</strong> The short pays <code>q</code> times the moving
                price of the subnet into the pot that the subnet&apos;s stakers share. The rest of
                custody goes back to the holder.
              </li>
            </ol>
          </div>
          <div className={layout.prose}>
            <p className={layout.subhead}>Worked example</p>
            <p>
              A pool holds 50,000 TAO and 500,000 alpha, so the spot price is 0.1 TAO. The base rate
              of the subnet is 20% a year. The numbers leave out the swap fee.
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
                  The chain mints <code>q</code> = 5,000 alpha and sells it. The sale pays{' '}
                  <code>P</code>.
                </td>
                <td className={layout.number}>P = 495.05 TAO</td>
              </tr>
              <tr>
                <td>Cover</td>
                <td>
                  The short is 5,000 × 0.1 = 500 TAO in size. Collateral and proceeds must reach 4
                  times that.
                </td>
                <td className={layout.number}>C ≥ 1,504.95 TAO</td>
              </tr>
              <tr>
                <td>Interest</td>
                <td>
                  20% a year on the value of the alpha owed, about 490 TAO after the sale moved the
                  price.
                </td>
                <td className={layout.number}>
                  0.067 TAO each check-up
                  <br />
                  1.88 TAO in 7 days
                </td>
              </tr>
              <tr>
                <td>Close, price 20% lower</td>
                <td>The buy-back of 5,000 alpha costs 395.62 TAO. The holder gets 1,602.50 TAO.</td>
                <td className={layout.number}>+97.55 TAO</td>
              </tr>
              <tr>
                <td>Close, price unchanged</td>
                <td>The buy-back costs 495.05 TAO. The holder gets 1,503.07 TAO.</td>
                <td className={layout.number}>−1.88 TAO</td>
              </tr>
              <tr>
                <td>Close, price 30% higher</td>
                <td>The buy-back costs 644.47 TAO. The holder gets 1,353.65 TAO.</td>
                <td className={layout.number}>−151.30 TAO</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              Each close is after 7 days and counts 1.88 TAO of interest. The last column is the
              result against the collateral that the holder locked.
            </p>
            <p>
              If the price rises to about 3.9 times the price at the open, the buy-back costs more
              than the 2,000 TAO in custody. From there the holder cannot close. The short keeps
              paying interest until the price comes back or the collateral runs out. The most the
              holder can lose is the collateral.
            </p>
          </div>
        </section>

        <section className={styles.section} id='longs'>
          <h2 className={styles.subtitle}>Longs</h2>
          <div className={layout.prose}>
            <p>
              A long borrows TAO from the pool of a subnet. The borrower locks alpha as collateral.
              The pool does not sell anything: the chain takes the TAO out of the pool together
              with a matching amount of alpha, so the two reserves keep their ratio and the price
              does not move. The pool is a little thinner while the long is open.
            </p>
            <ol className={`${styles.list} ${layout.ordered}`}>
              <li>
                <strong>Open.</strong>{' '}
                <code>open_long(netuid, lifted_tao, collateral_alpha, hotkey)</code> takes{' '}
                <code>A</code> alpha out of the holder&apos;s stake on <code>hotkey</code> and
                locks it. The chain takes <code>L</code> TAO and the matching alpha out of the pool
                and pays <code>L</code> to the holder&apos;s free balance. Stake that a conviction
                lock or a miner collateral holds cannot be used.
              </li>
              <li>
                <strong>While it is open.</strong> The locked alpha is not stake and earns no
                emission. Once in every 6 hours, at a random block, a check-up works out the
                interest on <code>L</code> since the check-up before, sells
                the least collateral that pays it into the pool, and burns the TAO from that sale.
                Interest is never taken from the free balance.
              </li>
              <li>
                <strong>Close.</strong> <code>close_long(netuid)</code> settles the interest, takes
                exactly <code>L</code> TAO from the holder&apos;s free balance, puts it and the
                lifted alpha back into the pool, and returns the rest of <code>A</code> to the
                holder&apos;s stake on the same hotkey. Without <code>L</code> TAO in the free
                balance the close fails with <code>InsufficientBalance</code>.
              </li>
              <li>
                <strong>Where the collateral goes back.</strong> While a long is open, its hotkey
                stays on the holder&apos;s list of staking hotkeys. Collateral always goes back to
                a stake the holder can unstake. If the hotkey of the open cannot take it (for
                example, a hotkey swap retired it and its address is reserved), the collateral
                goes to the owner hotkey of the subnet, under the same coldkey. If that hotkey
                cannot take it either, the long is not ended: a close fails with{' '}
                <code>HotKeyAccountNotExists</code>, and an expiry is tried again at each
                check-up.
              </li>
              <li>
                <strong>Default.</strong> A long defaults when a check-up leaves it no collateral,
                or at a random block of the day after its 50,400 blocks (7 days). The chain never
                takes <code>L</code>{' '}
                from the wallet. The pool keeps the least collateral whose sale would pay{' '}
                <code>L</code>, and gets the lifted alpha back. The rest of <code>A</code> returns
                to the holder&apos;s stake. The holder keeps <code>L</code>.
              </li>
              <li>
                <strong>Subnet dissolved.</strong> The collateral takes its share of the
                subnet&apos;s pot, as the same alpha would as stake. The holder is paid that share
                less <code>L</code>, in TAO.
              </li>
            </ol>
          </div>
          <div className={layout.prose}>
            <p className={layout.subhead}>Worked example</p>
            <p>
              The same pool: 50,000 TAO and 500,000 alpha, spot price 0.1 TAO. Stakers hold another
              1,400,000 alpha outside the pool, so the subnet has 1,900,000 alpha and the pool
              holds 26% of it. The base rate is 20% a year.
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
                <td>20% a year on 100 TAO, paid by small sales of collateral.</td>
                <td className={layout.number}>
                  0.014 TAO each check-up
                  <br />
                  0.38 TAO in 7 days
                </td>
              </tr>
              <tr>
                <td>Close</td>
                <td>
                  The holder repays 100 TAO. About 3.8 alpha went on interest in 7 days. The rest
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
        </section>

        <section className={styles.section} id='interest'>
          <h2 className={styles.subtitle}>How the interest rate works</h2>
          <div className={layout.prose}>
            <p>
              Shorts and longs use one rate rule. The rate has two parts: a <strong>base rate</strong>{' '}
              that depends on the subnet, and a step up with the <strong>utilisation</strong> of
              the position, which says how close the position is to being worth less than it owes.
            </p>
          </div>
          <Formula>
            {`y     =  2 × root proportion
base  =  min(cap, max(apr, y + margin))
rate  =  min(cap, base × max(1, u))

launch values:  apr = 20%   margin = 5 points   cap = 200%   (all a year)
so:             base = min(200%, max(20%, 2 × root proportion + 5 points))`}
          </Formula>
          <div className={layout.prose}>
            <p className={layout.subhead}>The base rate</p>
            <p>
              Borrowing must cost more than staking earns, or a borrower could stake what it borrowed
              and keep the difference. So the base rate follows the yield of the subnet&apos;s
              stakers. The chain uses a simple estimate of that yield: <code>y</code> is twice the
              root proportion of the subnet. The base rate is that estimate plus 5 points, and it is
              never below 20% a year or above 200% a year.
            </p>
            <p>
              The root proportion is a fraction from 0 to 1. A subnet with little alpha issued
              against the TAO staked on root has a high root proportion, and so a high base rate.
              From a root proportion of 97.5% the base rate is the cap.
            </p>
          </div>
          <Figure
            src='base-rate-vs-root-proportion.png'
            alt='Line chart of the base rate against the root proportion of the subnet. The rate is flat at 20% a year up to a root proportion of 7.5%, then rises in a straight line, 5 points above twice the root proportion, and is capped at 200% a year from a root proportion of 97.5%. Two marked points: root proportion 12.83% gives 30.66%, and 96% gives 197%.'
            width={1513}
            height={902}
          >
            The base rate against the root proportion, at the launch values.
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
                <td>up to 7.5%</td>
                <td>up to 15%</td>
                <td className={layout.number}>20% (the floor)</td>
              </tr>
              <tr>
                <td>12.83%</td>
                <td>25.66%</td>
                <td className={layout.number}>30.66%</td>
              </tr>
              <tr>
                <td>25%</td>
                <td>50%</td>
                <td className={layout.number}>55%</td>
              </tr>
              <tr>
                <td>50%</td>
                <td>100%</td>
                <td className={layout.number}>105%</td>
              </tr>
              <tr>
                <td>96%</td>
                <td>192%</td>
                <td className={layout.number}>197%</td>
              </tr>
              <tr>
                <td>97.5% and above</td>
                <td>195% and above</td>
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
                <strong>Long:</strong> <code>u = L ÷ sale(A)</code>, the borrowed TAO against what a
                sale of the collateral into the pool would pay now. In the worked example it starts
                near 0.14. It reaches 1 when the collateral would sell for no more than the loan.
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
            alt='Line chart of the rate against utilisation for four base rates: 20%, 30.66%, 55% and 105% a year. Each line is flat at its base rate until the utilisation is 1, then rises in a straight line and stops at the cap of 200% a year. The line of the 20% base rate reaches the cap at a utilisation of 10, the 105% line at about 1.9.'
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
                value of the alpha it owes at the spot price of each block. A long pays on{' '}
                <code>L</code>.
              </li>
              <li>
                It is charged at the check-ups, once in every window of 1,800 blocks at a random
                block, and when a position is closed or ended by the chain.
              </li>
              <li>
                <strong>Short interest</strong> is taken from <code>C</code>. It buys alpha from
                the pool, and that alpha is burned. If the pool cannot take that buy, the TAO goes
                into the pool and the interest still counts as paid.
              </li>
              <li>
                <strong>Long interest</strong> is paid by a sale of collateral. The TAO from the
                sale is burned. The sale always counts as done, whatever the pool pays for it.
              </li>
              <li>
                These trades are made by the chain and pay no swap fee. The sale of{' '}
                <code>open_short</code> and the buy-back of <code>close_short</code> are the
                holder&apos;s own trades and pay the normal fee.
              </li>
              <li>
                A change of a rate parameter by root applies in the block of the call. There is no
                delay.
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
                The spot price is read at the start of the block, before the short&apos;s own sale
                and before any other trade of the block. The short is held to the price the block
                began with.
              </li>
              <li>
                In practice the holder locks about 3 TAO of collateral for each TAO of alpha it
                shorts.
              </li>
            </ul>
            <p className={layout.subhead}>Cover of a long: the dump cover</p>
            <p>
              The cover of a long counts alpha. It reads no price, so a pump before the open gains
              nothing. It asks one question: if the borrower never repays, and every other holder
              sells all the alpha of the subnet into the pool, does the pool still end whole?
            </p>
          </div>
          <Formula>
            {`A + lifted alpha  ≥  X × (1 - (1 - l)^(1 / w))  +  h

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
                The cover grows faster than the loan. One long split over many accounts gets no
                more TAO for the same alpha.
              </li>
              <li>
                <code>X</code> is the supply at the open and nothing more. Alpha that the chain
                emits later, and alpha that shorts mint, are not counted.
              </li>
            </ul>
          </div>
          <Figure
            src='long-collateral-vs-pool-share.png'
            alt="Two line charts for a long at the 1% lift cap, against the share of the subnet's alpha that is in the pool. Left: the collateral needed as a multiple of the loan falls from about 23 times at a 10% share to about 1 time at a 100% share. Right: the loan-to-value rises from about 4% at a 10% share to 97% at a 100% share. Two mainnet pools are marked: Chutes, where the pool holds 47% of the alpha, at 3.4 times and a loan-to-value of 30%; Lium, where the pool holds 25%, at 7.4 times and 14%."
            width={2009}
            height={934}
          >
            Collateral and loan-to-value of the largest long the 1% cap allows, by the pool&apos;s
            share of the subnet&apos;s alpha. The marks are two mainnet pools at block 9,649,540
            (2026-12-04 UTC).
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
                <td className={layout.number}>22.7 ×</td>
                <td className={layout.number}>4%</td>
              </tr>
              <tr>
                <td>25%</td>
                <td className={layout.number}>7.6 ×</td>
                <td className={layout.number}>13%</td>
              </tr>
              <tr>
                <td>25.5% (Lium, subnet 51)</td>
                <td className={layout.number}>7.4 ×</td>
                <td className={layout.number}>14%</td>
              </tr>
              <tr>
                <td>47.2% (Chutes, subnet 64)</td>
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
              The table is for a 50/50 pool at the launch values, with a loan at the 1% cap. The
              collateral is valued at the spot price. On the Chutes pool that loan is about 1,860
              TAO against about 108,000 alpha. On the Lium pool it is about 1,840 TAO against about
              122,000 alpha.
            </p>
            <p className={layout.subhead}>Size limits</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Shorts:</strong> the sale proceeds of all open shorts of a subnet may be at
                most 1% of its pool TAO at the start of the block, less the new sale.
              </li>
              <li>
                <strong>Longs:</strong> the borrowed TAO of all open longs of a subnet may be at
                most 1% of its pool TAO after the new lift, at the start of the block and now.
              </li>
              <li>
                Each cap is shared by all positions of that side on the subnet. One position can
                fill it.
              </li>
              <li>
                A coldkey may hold one short and one long on a subnet, and 32 positions in all.
              </li>
              <li>
                A position can open only on a subnet that receives emission and is not being
                dissolved.
              </li>
            </ul>
          </div>
        </section>

        <section className={styles.section} id='parameters'>
          <h2 className={styles.subtitle}>Parameters</h2>
          <div className={layout.prose}>
            <p>
              Every parameter is set by a root call, within the bounds below. A change applies in
              the block of the call. The first upgrade writes the launch values. A later change of a
              launch value in the code does not move a chain that is already running.
            </p>
          </div>
          <Table>
            <thead>
              <tr>
                <th>Parameter</th>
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
                  cap on the shorts of a subnet
                </td>
                <td>100 (1% of the pool TAO)</td>
                <td>1 to 10,000</td>
                <td>
                  <code>set_short_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_short_duration_blocks</code>
                </td>
                <td>50,400 (7 days)</td>
                <td>7,200 to 2,628,000</td>
                <td>
                  <code>set_short_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>dump_cover_bps</code>
                  <br />
                  scale of the cover of a long
                </td>
                <td>10,000 (the whole cover)</td>
                <td>0 to 100,000; 0 turns the cover check off</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_long_share_bps</code>
                  <br />
                  cap on the longs of a subnet
                </td>
                <td>100 (1% of the pool TAO)</td>
                <td>1 to 10,000</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_long_duration_blocks</code>
                </td>
                <td>50,400 (7 days)</td>
                <td>7,200 to 2,628,000</td>
                <td>
                  <code>set_long_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>min_notional</code>
                  <br />
                  smallest position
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
                  floor of the base rate
                </td>
                <td>2,000 (20% a year)</td>
                <td>1 to 10,000</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>yield_margin_bps</code>
                  <br />
                  margin over the yield estimate
                </td>
                <td>500 (5 points)</td>
                <td>0 to 10,000</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>rate_cap_bps</code>
                  <br />
                  highest rate
                </td>
                <td>20,000 (200% a year)</td>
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
                  blocks of a check-up window
                </td>
                <td>1,800 (6 hours)</td>
                <td>1 to 7,200</td>
                <td>
                  <code>set_lending_params</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_charges_per_block</code>
                </td>
                <td>32</td>
                <td>1 to 64</td>
                <td>
                  <code>set_work_budgets</code>
                </td>
              </tr>
              <tr>
                <td>
                  <code>max_expiries_per_block</code>
                </td>
                <td>16</td>
                <td>1 to 16</td>
                <td>
                  <code>set_work_budgets</code>
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              Rates and shares are in basis points: 10,000 basis points are 100%. The interest
              parameters, the smallest position and the two work budgets are shared by shorts and
              longs. The work budgets say how many check-ups and expiries the chain runs in one
              block. Work above a budget waits for the next block. A budget above its upper bound
              is stored as that bound.
            </p>
          </div>
        </section>

        <section className={styles.section} id='reference'>
          <h2 className={styles.subtitle}>Calls, events, errors and runtime API</h2>
          <div className={layout.prose}>
            <p>
              The pallet is <code>Lending</code>, at pallet index 34. Amounts are in rao: 1 TAO or 1
              alpha is 1,000,000,000 rao.
            </p>
            <p className={layout.subhead}>Calls</p>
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
                  <code>open_short(netuid, q, collateral, min_tao_out)</code>
                </td>
                <td>0</td>
                <td>signed</td>
                <td>
                  Mints and sells <code>q</code> alpha, locks the proceeds with the collateral.{' '}
                  <DocLink href='/docs/tx/open-short'>Guide</DocLink>
                </td>
              </tr>
              <tr>
                <td>
                  <code>close_short(netuid, max_tao_in)</code>
                </td>
                <td>1</td>
                <td>signed</td>
                <td>
                  Buys <code>q</code> back for at most <code>max_tao_in</code>, burns it, refunds
                  the rest. <DocLink href='/docs/tx/close-short'>Guide</DocLink>
                </td>
              </tr>
              <tr>
                <td>
                  <code>open_long(netuid, lifted_tao, collateral_alpha, hotkey)</code>
                </td>
                <td>2</td>
                <td>signed</td>
                <td>
                  Locks alpha from the stake on <code>hotkey</code> and pays{' '}
                  <code>lifted_tao</code> to the caller.{' '}
                  <DocLink href='/docs/tx/open-long'>Guide</DocLink>
                </td>
              </tr>
              <tr>
                <td>
                  <code>close_long(netuid)</code>
                </td>
                <td>3</td>
                <td>signed</td>
                <td>
                  Takes the borrowed TAO from the caller and returns the collateral.{' '}
                  <DocLink href='/docs/tx/close-long'>Guide</DocLink>
                </td>
              </tr>
              <tr>
                <td>
                  <code>set_is_shorting_enabled(enabled)</code>
                </td>
                <td>10</td>
                <td>root</td>
                <td>Allows or stops new shorts.</td>
              </tr>
              <tr>
                <td>
                  <code>set_short_params(params)</code>
                </td>
                <td>11</td>
                <td>root</td>
                <td>Sets the cover multiple, the cap and the longest life of shorts.</td>
              </tr>
              <tr>
                <td>
                  <code>set_lending_params(params)</code>
                </td>
                <td>12</td>
                <td>root</td>
                <td>Sets the smallest position, the rates and the check-up interval.</td>
              </tr>
              <tr>
                <td>
                  <code>set_work_budgets(budgets)</code>
                </td>
                <td>13</td>
                <td>root</td>
                <td>Sets the check-ups and the expiries the chain runs in one block.</td>
              </tr>
              <tr>
                <td>
                  <code>set_is_longing_enabled(enabled)</code>
                </td>
                <td>14</td>
                <td>root</td>
                <td>Allows or stops new longs.</td>
              </tr>
              <tr>
                <td>
                  <code>set_long_params(params)</code>
                </td>
                <td>15</td>
                <td>root</td>
                <td>Sets the cover scale, the cap and the longest life of longs.</td>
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
                  <code>PositionOpened</code>, <code>PositionClosed</code>
                </td>
                <td>A short was opened, or closed by its holder.</td>
              </tr>
              <tr>
                <td>
                  <code>InterestCharged</code>
                </td>
                <td>
                  A short paid interest: <code>tao</code> left its collateral and bought{' '}
                  <code>alpha_burned</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortExpired</code>, <code>ShortOverdue</code>
                </td>
                <td>
                  The chain closed a short in its end window or at a later retry, or could not
                  close it in its end window.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortDefaulted</code>
                </td>
                <td>
                  A short defaulted. <code>tao_to_pool</code> is the TAO that went into the pool with
                  no alpha out, and <code>residual_alpha</code> is the alpha that was not bought
                  back.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongOpened</code>, <code>LongClosed</code>
                </td>
                <td>A long was opened, or closed by its holder.</td>
              </tr>
              <tr>
                <td>
                  <code>LongInterestCharged</code>
                </td>
                <td>
                  A long paid interest: <code>alpha_sold</code> left its collateral and{' '}
                  <code>burned</code> TAO was burned.
                </td>
              </tr>
              <tr>
                <td>
                  <code>LongDefaulted</code>, <code>LongExpired</code>
                </td>
                <td>
                  A long defaulted at a check-up, or in its end window. <code>alpha_kept</code> stayed
                  in the pool and <code>alpha_refunded</code> went back to stake.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CollateralReturnedToOwnerHotkey</code>
                </td>
                <td>
                  The collateral of a long went to the holder&apos;s stake on the owner hotkey of
                  the subnet, because the hotkey of the open could not take it.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CollateralReturnRefused</code>
                </td>
                <td>
                  The chain came to end a long and no hotkey could take its collateral. The long
                  stays open, and the chain tries again at each check-up.
                </td>
              </tr>
              <tr>
                <td>
                  <code>ShortSettledOnDissolution</code>, <code>LongSettledOnDissolution</code>
                </td>
                <td>A position was settled because its subnet was dissolved.</td>
              </tr>
              <tr>
                <td>
                  <code>PositionRekeyed</code>
                </td>
                <td>A coldkey swap moved a position to the new coldkey.</td>
              </tr>
              <tr>
                <td>
                  <code>IsShortingEnabledSet</code>, <code>IsLongingEnabledSet</code>,{' '}
                  <code>ShortParamsSet</code>, <code>LongParamsSet</code>,{' '}
                  <code>LendingParamsSet</code>
                </td>
                <td>Root changed a switch or a parameter group.</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Errors</p>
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
                  <code>ShortingDisabled</code>, <code>LongingDisabled</code>
                </td>
                <td>The switch of that side is off.</td>
              </tr>
              <tr>
                <td>
                  <code>SubnetNotInEmission</code>, <code>DissolutionInProgress</code>
                </td>
                <td>The subnet receives no emission, or it is being dissolved.</td>
              </tr>
              <tr>
                <td>
                  <code>PositionExists</code>, <code>TooManyPositions</code>,{' '}
                  <code>NoPosition</code>
                </td>
                <td>
                  The coldkey already has a position of that side on the subnet, has 32 positions,
                  or has none to close.
                </td>
              </tr>
              <tr>
                <td>
                  <code>BelowMinNotional</code>, <code>InvalidAmount</code>,{' '}
                  <code>AlphaSupplyCap</code>
                </td>
                <td>
                  The position is below the smallest size, an amount is zero or too large for the
                  pool, or the mint would pass the 21,000,000 alpha limit.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CoverageNotMet</code>
                </td>
                <td>The collateral is below the cover.</td>
              </tr>
              <tr>
                <td>
                  <code>ShortInterestCapExceeded</code>, <code>LongInterestCapExceeded</code>
                </td>
                <td>The open would pass the cap of that side on the subnet.</td>
              </tr>
              <tr>
                <td>
                  <code>SlippageExceeded</code>
                </td>
                <td>
                  The sale of an open pays less than <code>min_tao_out</code>, or the buy-back of a
                  close costs more than <code>max_tao_in</code>.
                </td>
              </tr>
              <tr>
                <td>
                  <code>CloseInsolvent</code>
                </td>
                <td>
                  The proceeds and the collateral of a short cannot pay for its buy-back. A long
                  never fails with this error.
                </td>
              </tr>
              <tr>
                <td>
                  <code>InsufficientBalance</code>, <code>InsufficientStake</code>
                </td>
                <td>
                  The caller cannot pay the collateral of a short or the repayment of a long, or has
                  too little free stake on the hotkey for the collateral of a long.
                </td>
              </tr>
              <tr>
                <td>
                  <code>InvalidParams</code>, <code>Overflow</code>
                </td>
                <td>A root parameter is out of bounds, or an amount does not fit.</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p>
              Each error has a page with its cause and what to do, for example{' '}
              <DocLink href='/docs/errors/chain/CoverageNotMet'>CoverageNotMet</DocLink> and{' '}
              <DocLink href='/docs/errors/chain/CloseInsolvent'>CloseInsolvent</DocLink>.
            </p>
            <p className={layout.subhead}>Runtime API</p>
            <p>
              <code>LendingRuntimeApi</code> gives read-only views. A quote runs the real trade and
              rolls it back, so it reports what the call would do in this block.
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
                  <code>params()</code>, <code>long_params()</code>
                </td>
                <td>The two switches, every parameter in force and the work budgets.</td>
              </tr>
              <tr>
                <td>
                  <code>market(netuid)</code>
                </td>
                <td>
                  The pool, the spot price, what shorts and longs have open, the room left under
                  each cap, the yield estimate and the base rate.
                </td>
              </tr>
              <tr>
                <td>
                  <code>position(coldkey, netuid)</code>, <code>positions_of(coldkey)</code>
                </td>
                <td>One short, or every short of a coldkey.</td>
              </tr>
              <tr>
                <td>
                  <code>long_position(coldkey, netuid)</code>, <code>longs_of(coldkey)</code>
                </td>
                <td>One long, or every long of a coldkey.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_open_short(netuid, q)</code>
                </td>
                <td>What the sale would pay, and the least collateral.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_close_short(coldkey, netuid)</code>
                </td>
                <td>The interest, the cost of the buy-back and the refund.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_open_long(netuid, lifted_tao, collateral_alpha)</code>
                </td>
                <td>The lifted alpha and the alpha the cover asks for.</td>
              </tr>
              <tr>
                <td>
                  <code>quote_close_long(coldkey, netuid)</code>
                </td>
                <td>The interest, the collateral sold for it and the collateral returned.</td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>Storage</p>
            <p>
              Positions are in <code>Lending.Positions</code> (shorts) and{' '}
              <code>Lending.LongPositions</code> (longs), keyed by subnet and coldkey, and{' '}
              <code>Lending.HolderPositions</code> lists the positions of a coldkey. The books of a
              subnet are <code>SyntheticOutstanding</code> (alpha that shorts owe),{' '}
              <code>ShortProceedsTotal</code>, <code>ResidualAlpha</code>,{' '}
              <code>LongLiftTotal</code> and <code>LongCollateralTotal</code>. The parameters are in{' '}
              <code>ShortParamsStore</code>, <code>LongParamsStore</code>,{' '}
              <code>LendingParamsStore</code> and <code>WorkBudgetsStore</code>.
            </p>
          </div>
        </section>

        <section className={styles.section} id='sdk'>
          <h2 className={styles.subtitle}>Python SDK and btcli</h2>
          <div className={layout.prose}>
            <p>
              <strong>Python SDK 11.3.10</strong> adds a command group, <code>btcli lending</code>,
              and the matching intents and reads. A short takes the alpha you want to sell, and the
              command prints the TAO collateral that sale needs. A borrow walks away with the TAO.
              Pass the alpha to lock and it prints the most TAO that collateral can borrow. Pass the
              TAO to borrow and it prints the alpha that loan requires. It shows this quote before it
              asks
              for a signature, and{' '}
              <code>--dry-run</code> shows it without a submission.
            </p>
          </div>
          <Code
            language='bash'
            code={`uv pip install "bittensor==11.3.10"

# The lending market of a subnet, and the parameters in force
btcli lending market --netuid 64
btcli lending params

# Short 5,000 alpha. The command prints the TAO collateral this needs.
btcli lending short open --netuid 64 --alpha 5000
btcli lending short close --netuid 64

# Lock this alpha. Prints the most TAO this collateral can borrow.
btcli lending borrow open --netuid 64 --alpha <amount> --hotkey HOTKEY
# Borrow this TAO. Prints the alpha this loan requires.
btcli lending borrow open --netuid 64 --tao <amount> --hotkey HOTKEY
btcli lending borrow close --netuid 64

# Buy alpha with borrowed TAO. The alpha stays locked until the close.
btcli lending long open --netuid 64 --alpha <amount> --hotkey HOTKEY
btcli lending long close --netuid 64

# Every position of the coldkey, and what a close would do now
btcli lending positions
btcli lending show --netuid 64`}
          />
          <div className={layout.prose}>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <code>borrow open --alpha</code> prints the most TAO that alpha can borrow.{' '}
                <code>borrow open --tao</code> prints the least alpha that loan requires. The alpha
                comes from the stake on <code>--hotkey</code>. The command stops before the
                signature when that stake cannot pay the collateral.
              </li>
              <li>
                <code>short open</code> and <code>short close</code> set their price bound from the
                quote and <code>--rate-tolerance</code> (5% by default).
              </li>
              <li>
                In Python the intents are <code>bt.OpenShort</code>, <code>bt.CloseShort</code>,{' '}
                <code>bt.OpenLong</code> and <code>bt.CloseLong</code>, and the reads are on{' '}
                <code>client.lending</code>:{' '}
                <DocLink href='/docs/query/lending-market'>lending_market</DocLink>,{' '}
                <DocLink href='/docs/query/lending-params'>lending_params</DocLink>, the positions
                and the four quotes.
              </li>
              <li>
                The root calls have commands too: <code>set-shorting-enabled</code>,{' '}
                <code>set-longing-enabled</code>, <code>set-short-params</code>,{' '}
                <code>set-long-params</code>, <code>set-lending-params</code> and{' '}
                <code>set-work-budgets</code>.
              </li>
              <li>
                <code>bittensor-core</code> 0.1.17 has no code change. It is the paired release of
                the SDK.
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
                <th>What changes in V500</th>
              </tr>
            </thead>
            <tbody>
              <tr>
                <td>Versions</td>
                <td>
                  The runtime <code>spec_version</code> is <strong>500</strong>. The{' '}
                  <code>transaction_version</code> stays at <strong>2</strong>.
                </td>
              </tr>
              <tr>
                <td>New pallet</td>
                <td>
                  <code>Lending</code> at pallet index 34. No existing pallet index or call index
                  moves.
                </td>
              </tr>
              <tr>
                <td>Storage migration</td>
                <td>
                  None for existing storage. The upgrade writes the launch parameters of lending
                  and sets every switch to off. The step runs at every upgrade and writes only what
                  is not stored yet, so a later run changes nothing.
                </td>
              </tr>
              <tr>
                <td>Emission and deregistration</td>
                <td>
                  Not changed. Lending adds no price average and writes no price that emission or
                  the deregistration ranking reads.
                </td>
              </tr>
              <tr>
                <td>Coldkey swap</td>
                <td>
                  A swap moves every lending position of the old coldkey to the new one. A swap is
                  refused when the new coldkey holds any open position:{' '}
                  <code>announce_coldkey_swap_v2</code> fails before its fee, and a swap that is
                  carried out reverts whole. The new error is{' '}
                  <code>ColdkeySwapDestinationHasLendingPositions</code>.
                </td>
              </tr>
              <tr>
                <td>Subnet dissolution</td>
                <td>
                  The cleanup of a dissolved subnet settles every short and every long of the subnet
                  in one step, before it pays the stakers. From the moment a subnet is marked for
                  dissolution, its positions can neither open nor close.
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
                  Lending works in <code>on_initialize</code>: a record of each subnet&apos;s pool at
                  the start of the block while a switch is on, one step for each subnet with open
                  positions, and the check-ups and ends of the block, within the two work budgets.
                  The hook reads the positions that are due in the block, and not the others. With
                  the budgets at their upper bounds this is at most 8.89% of a block by the
                  measured weights.
                </td>
              </tr>
            </tbody>
          </Table>
          <div className={layout.prose}>
            <p className={layout.subhead}>What to do</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Node operators:</strong> upgrade as for any runtime upgrade. There is no
                new node flag and no new host function.
              </li>
              <li>
                <strong>Wallets, explorers and indexers:</strong> refresh the runtime metadata at
                activation. Decode the new <code>Lending</code> events and calls. Rebuild any
                signing payload that was prepared under an older runtime.
              </li>
              <li>
                <strong>Stakers and subnet owners:</strong> nothing changes until root turns a side
                on. Read the <Anchor href='#risks'>risks</Anchor> below.
              </li>
              <li>
                <strong>Sudo signers:</strong> lending starts with{' '}
                <code>set_is_shorting_enabled(true)</code>,{' '}
                <code>set_is_longing_enabled(true)</code> or{' '}
                <code>set_is_buy_longing_enabled(true)</code>. The switches are independent.
                Positions open from the block after the first switch is turned on.
                Regenerate and review pending root proposals after the upgrade.
              </li>
              <li>
                <strong>Python users:</strong> install <code>bittensor</code> 11.3.10 for the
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
                <strong>The close by the chain has no price limit.</strong> After 7 days the chain
                buys the alpha back at a random block of the next day, at the price of that block.
                No one can know that block, so no one can move the price for it. Close the short
                yourself, with your own limit, before the 7 days end. A short that the chain
                cannot close pays the highest rate from then on.
              </li>
              <li>
                <strong>The rate can rise.</strong> It follows the root proportion of the subnet and
                the price, and root can change the rate parameters at once.
              </li>
            </ul>
            <p className={layout.subhead}>For the holder of a long</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>A long that is not repaid within 7 days defaults</strong>, at a random
                block of the next day. The pool keeps
                the collateral whose sale would pay the loan. At a lower price that is more alpha,
                and it can be all of it.
              </li>
              <li>
                <strong>Interest sells collateral at the pool price.</strong> When the alpha price
                falls, each check-up sells more alpha, and the rate rises towards the cap as the
                collateral comes close to the value of the loan.
              </li>
              <li>
                <strong>A pool that cannot take a sale takes the collateral.</strong> If the
                collateral would sell for nothing at a check-up or at a close, all of it goes into
                the pool.
              </li>
              <li>
                <strong>Locked collateral earns no emission</strong>, and the cover is high where
                the pool holds a small share of the alpha.
              </li>
            </ul>
            <p className={layout.subhead}>For stakers and subnet owners</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>Shorts add alpha.</strong> A short mints alpha and sells it, which lowers
                the price. The cap holds the proceeds of all shorts of a subnet to 1% of its pool
                TAO at launch, which is a price move of about 2%. Alpha that a defaulted short did
                not buy back stays in the supply.
              </li>
              <li>
                <strong>A short can gain from a deregistration.</strong> Shorts are settled at the
                moving price of a dissolved subnet, and what they pay goes into the pot of its
                stakers.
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
                <strong>The block of a check-up or of an end is random.</strong> The hash of the
                block before decides it, so no one can work it out ahead of time. You cannot
                know the exact block either. The producer of the block before sees that hash
                first. If more positions than the per-block work budget are still waiting at the
                last block of their window, the rest follow in the next blocks.
              </li>
            </ul>
            <p className={layout.subhead}>For the network</p>
            <ul className={`${styles.list} ${layout.bullets}`}>
              <li>
                <strong>The settlement of a dissolved subnet is one step.</strong> Its weight grows
                with the number of positions on that subnet and has no hard limit. At the launch
                caps it is at most about 7% of a block on the largest pool of mainnet. Root should
                weigh this before it raises a cap or lowers the smallest position.
              </li>
              <li>
                <strong>The weights were measured on development hardware</strong>, not on the
                reference hardware of the network.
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
                rule, the invariants and the list of decisions.
              </li>
              <li>
                <DocLink href='/docs/lending/SPEC-longs'>The specification of longs</DocLink>: the
                dump cover, its reasoning and its limits.
              </li>
              <li>
                Transaction guides: <DocLink href='/docs/tx/open-short'>open-short</DocLink>,{' '}
                <DocLink href='/docs/tx/close-short'>close-short</DocLink>,{' '}
                <DocLink href='/docs/tx/open-long'>open-long</DocLink> and{' '}
                <DocLink href='/docs/tx/close-long'>close-long</DocLink>.
              </li>
              <li>
                Queries: <DocLink href='/docs/query/lending-market'>lending-market</DocLink>,{' '}
                <DocLink href='/docs/query/quote-open-short'>quote-open-short</DocLink> and{' '}
                <DocLink href='/docs/query/quote-open-long'>quote-open-long</DocLink>.
              </li>
            </ul>
          </div>
        </section>
    </div>
  );
}
