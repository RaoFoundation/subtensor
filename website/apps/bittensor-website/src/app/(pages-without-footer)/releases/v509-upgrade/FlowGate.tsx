'use client';

import {useRef, useState} from 'react';
import replay from './replay.json';
import s from './flow.module.css';

// End-of-window values projected using the 509 clocks. Only aggregate amounts leave the replay.
// Rows: subnet, price, base credit, burn, decaying lock, perpetual lock, liquid stake.
// The final four columns are the incremental TAO at a 100% bonus held throughout the window.
const {rows: sample, midpoint, emissionRao: priceWeights} = replay;
const count = sample.length;

// SubnetTaoInEmission + SubnetExcessTao at replay.block, aligned with sample.
const sum = (xs: number[]) => xs.reduce((a, b) => a + b, 0);
const priceTotal = sum(priceWeights);
const pct = (x: number) => (x > 0 && x < 0.0001 ? '<0.01%' : (100 * x).toFixed(2) + '%');
const columns = [
  ['rank', 'Rank', ''],
  ['id', 'Subnet', ''],
  ['flow', 'Credited TAO', ''],
  ['p', 'Moving price', 'TAO / alpha'],
  ['effective', 'Matured price', 'TAO / alpha'],
  ['pricePass', 'Price gate', 'Passed'],
  ['flowPass', 'Flow gate', 'Passed'],
  ['price', 'Current %', 'Recorded'],
  ['share', 'Proposed %', 'Emission'],
] as const;
type SortKey = (typeof columns)[number][0];

const zero = [0, 0, 0, 0];
const initialT = 50;

// Registration funding ages on the same two clocks as pending purchases.
// It only affects the matured price, never the credited-flow score.
function pendingFunding(i: number) {
  const [funding, registered] = replay.funding[i];
  const age = replay.block - registered;
  return funding * Math.exp(-age / 432000 - age / 216000);
}
function matureFraction(i: number) {
  const [pending, reserve] = replay.poolBalances[i];
  return reserve > 0 ? Math.max(0, 1 - (pending + pendingFunding(i)) / reserve) : 0;
}
function calculate(
  bonus: number[],
  temperature: number,
  matureOnly: boolean,
  priceGate = true,
  flowGate = true,
) {
  const sorted = sample
    .map(([id, p, base, ...exposures], i) => ({
      id,
      p,
      // Pending purchase TAO and the TAO reserve at the same block, in TAO.
      pendingSeed: pendingFunding(i),
      pendingBuys: replay.poolBalances[i][0],
      effective: matureOnly ? p * matureFraction(i) : p,
      flow: base + exposures.reduce((v, x, j) => v + (x * bonus[j]) / 100, 0),
      price: priceWeights[i] / priceTotal,
    }))
    .sort(
      (a, b) => Number(b.effective > 0) - Number(a.effective > 0) || b.flow - a.flow || a.id - b.id,
    );
  // At a bar refresh, normalizing every price cancels in the ratio of bar to price.
  const prices = sorted
    .map((r) => r.effective)
    .filter((p) => p > 0)
    .sort((a, b) => b - a);
  const bar = prices[Math.min(midpoint, prices.length) - 1] ?? 0;
  const staged = sorted.map((r, i) => {
    const rank = r.effective > 0 ? i + 1 : 0;
    const pricePass = !priceGate ? 1 : rank ? 1 / (1 + (bar / r.effective) ** replay.exponent) : 0;
    const flowPass = !flowGate ? 1 : rank ? 1 / (1 + Math.exp((rank - midpoint) / temperature)) : 0;
    return {...r, rank, pricePass, flowPass, weight: r.effective * pricePass * flowPass};
  });
  const total = sum(staged.map((r) => r.weight));
  return staged.map((r) => ({...r, share: total ? r.weight / total : 0}));
}
const baseline = calculate(zero, initialT, true);
export function FlowGate() {
  const [subnet, setSubnet] = useState(baseline[midpoint - 1].id);
  const [temperature, setTemperature] = useState(initialT);
  const [bonus, setBonus] = useState(zero);
  const [all, expand] = useState(true);
  const [sort, setSort] = useState<{key: SortKey; ascending: boolean}>({
    key: 'price',
    ascending: false,
  });
  const tableBox = useRef<HTMLDivElement>(null);
  function sortBy(key: SortKey) {
    setSort({key, ascending: sort.key === key ? !sort.ascending : key === 'rank' || key === 'id'});
    expand(true);
    if (tableBox.current) tableBox.current.scrollTop = 0;
  }
  const [matureOnly, setMatureOnly] = useState(true);
  const [priceGate, setPriceGate] = useState(true);
  const [flowGate, setFlowGate] = useState(true);
  const rows = calculate(bonus, temperature, matureOnly, priceGate, flowGate);
  const ranked = rows.filter((r) => r.rank);
  const x = (r: number) => (100 * (r - 1)) / Math.max(1, ranked.length - 1);
  const ranks = [1, 28, midpoint, 68, 100, ranked.length];
  const current = rows.find((r) => r.id === subnet)!;
  const rank = current.rank;
  const select = (position: number) => setSubnet(rows[position - 1].id);
  const gate = (r: number) => 1 / (1 + Math.exp((r - midpoint) / temperature));
  const curve = ranked.map((r) => x(r.rank) + ',' + (100 - 100 * gate(r.rank))).join(' ');
  const visible = (
    all ? [...rows] : rows.filter((r) => ranks.includes(r.rank) || r.id === subnet)
  ).sort((a, b) => (sort.ascending ? 1 : -1) * (a[sort.key] - b[sort.key]) || a.id - b.id);
  return (
    <figure className={s.panel}>
      <figcaption>Flow gate · SN{current.id}</figcaption>
      <div className={s.stats} aria-live='polite'>
        <div>
          Current → proposed share
          <strong>
            {pct(current.price)} <span aria-hidden='true'>→</span>{' '}
            <b aria-label='Proposed'>{pct(current.share)}</b>
          </strong>
        </div>
        <div>
          Credited TAO
          <strong>{current.flow.toLocaleString('en-US', {maximumFractionDigits: 1})}</strong>
        </div>
        <div>
          Flow rank<strong>{rank ? '#' + rank : '—'}</strong>
        </div>
      </div>
      <div className={s.passes}>
        {!rank ? (
          'Zero price weight · Excluded from flow ranking'
        ) : (
          <>
            Price gate {priceGate ? pct(current.pricePass) : 'off'} · Flow gate{' '}
            {flowGate ? pct(current.flowPass) : 'off'}
          </>
        )}
      </div>
      {flowGate && rank > 0 && (
        <div className={s.plot}>
          <input
            type='range'
            aria-label='Credited flow rank'
            aria-valuetext={
              'Rank ' + rank + ', SN' + current.id + ', ' + pct(gate(rank)) + ' of price weight'
            }
            min={1}
            max={ranked.length}
            value={rank}
            onChange={(e) => select(Number(e.target.value))}
          />
          {[0, 50, 100].map((v) => (
            <div key={v} className={s.grid} style={{bottom: v + '%'}}>
              <span>{v}%</span>
            </div>
          ))}
          <svg aria-hidden='true' viewBox='0 0 100 100' preserveAspectRatio='none'>
            <defs>
              <linearGradient id='gateWash' x1='0' x2='0' y1='0' y2='1'>
                <stop stopColor='#be3452' stopOpacity='.14' />
                <stop offset='1' stopColor='#be3452' stopOpacity='.015' />
              </linearGradient>
            </defs>
            <polygon points={'0,100 ' + curve + ' 100,100'} fill='url(#gateWash)' />
            <polyline
              points={curve}
              stroke='#bf3953'
              strokeWidth='2'
              fill='none'
              vectorEffect='non-scaling-stroke'
            />
          </svg>
          <span className={s.mid} style={{left: x(midpoint) + '%'}} />
          <span className={s.line} style={{left: x(rank) + '%', height: 100 * gate(rank) + '%'}} />
          <span
            className={s.tag}
            style={{
              left: 'clamp(46px, ' + x(rank) + '%, 100% - 46px)',
              bottom: 100 * gate(rank) + '%',
            }}
          >
            {Number((100 * gate(rank)).toFixed(1))}% passes
          </span>
          {ranks.map((r) => (
            <span key={r} className={s.tick} style={{left: x(r) + '%'}}>
              {r}
            </span>
          ))}
        </div>
      )}
      <div className={s.controls}>
        <label>
          Temperature
          <input
            aria-label='Gate temperature'
            disabled={!flowGate}
            type='range'
            min={1}
            max={50}
            step={0.01}
            value={temperature}
            onChange={(e) => setTemperature(Number(e.target.value))}
          />
          <output>{temperature}</output>
        </label>
        <label>
          <input
            type='checkbox'
            aria-label='Use matured price'
            checked={matureOnly}
            onChange={(e) => setMatureOnly(e.target.checked)}
          />
          Matured price
        </label>
      </div>
      <details className={s.settings}>
        <summary>
          Price details &amp; scenarios
          {bonus[0] ? ' · Burn +50%' : bonus[2] ? ' · Perpetual lock +50%' : ''}
        </summary>
        <div className={s.examples}>
          <label>
            <input
              type='checkbox'
              checked={priceGate}
              onChange={(e) => setPriceGate(e.target.checked)}
            />{' '}
            Price gate
          </label>
          <label>
            <input
              type='checkbox'
              checked={flowGate}
              onChange={(e) => setFlowGate(e.target.checked)}
            />{' '}
            Flow gate
          </label>
        </div>
        <div className={s.adjustment}>
          <div>
            Moving price <strong>{current.p.toFixed(6)}</strong>
          </div>
          <div>
            Matured price <strong>{current.effective.toFixed(6)}</strong>
          </div>
          <div>
            Pending purchases <strong>{current.pendingBuys.toFixed(2)} TAO</strong>
          </div>
          <div>
            Pending initial funding <strong>{current.pendingSeed.toFixed(2)} TAO</strong>
          </div>
        </div>
        <div className={s.examples}>
          {[9.07, 24.59].map((t) => (
            <button
              type='button'
              key={t}
              aria-pressed={temperature === t}
              onClick={() => setTemperature(t)}
            >
              T = {t}
            </button>
          ))}
          <button
            type='button'
            aria-pressed={!!bonus[0]}
            onClick={() => setBonus(bonus[0] ? zero : [50, 0, 0, 0])}
          >
            Burn +50%
          </button>
          <button
            type='button'
            aria-pressed={!!bonus[2]}
            onClick={() => setBonus(bonus[2] ? zero : [0, 0, 50, 0])}
          >
            Perpetual lock +50%
          </button>
          <button
            type='button'
            onClick={() => {
              setBonus(zero);
              setMatureOnly(true);
              setPriceGate(true);
              setFlowGate(true);
              setTemperature(initialT);
            }}
          >
            Reset
          </button>
        </div>
      </details>
      <div className={s.tableBox} ref={tableBox}>
        <table>
          <caption>
            <span>Estimated shares · Dec 17, 2026</span>
          </caption>
          <thead>
            <tr>
              {columns.map(([key, label, detail]) => (
                <th
                  key={key}
                  scope='col'
                  aria-sort={
                    sort.key === key ? (sort.ascending ? 'ascending' : 'descending') : undefined
                  }
                >
                  <button type='button' onClick={() => sortBy(key)}>
                    {label}{' '}
                    <span aria-hidden='true'>
                      {sort.key === key ? (sort.ascending ? '↑' : '↓') : '↕'}
                    </span>
                    {detail && <small>{detail}</small>}
                  </button>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {visible.map((r) => (
              <tr key={r.id} className={r.id === subnet ? s.selected : undefined}>
                <td>{r.rank || '—'}</td>
                <th scope='row'>
                  <button type='button' onClick={() => setSubnet(r.id)}>
                    SN{r.id}
                  </button>
                </th>
                <td>{r.flow.toFixed(1)}</td>
                <td>{r.p.toFixed(6)}</td>
                <td>{r.effective.toFixed(6)}</td>
                <td>{priceGate ? pct(r.pricePass) : 'Off'}</td>
                <td>{!flowGate ? 'Off' : r.rank ? pct(r.flowPass) : '—'}</td>
                <td>{pct(r.price)}</td>
                <td>{pct(r.share)}</td>
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <button type='button' aria-expanded={all} onClick={() => expand(!all)}>
        {all ? 'Show sample' : 'Show all ' + count + ' subnets'}
      </button>
      <details>
        <summary>Method and limitations</summary>
        <p>
          This illustration uses the earlier account-based maturity model. We replay purchases and
          sales indexed by TaoStats from block 7,036,201 through 9,743,586. For newer subnets, the
          replay starts at their latest registration. Each subnet starts with zero flow credit. This
          estimates how the gate looks after history builds. The upgrade itself starts with empty
          counters. Current shares use each subnet’s recorded TAO injection plus excess TAO, divided
          by the total across all 133 subnets at the final block. The proposed column models a price
          bar refresh with the same eligible subnets. The price gate uses the 48th highest positive
          effective price and exponent 3. The flow gate ranks only subnets with positive weight
          after this step. A dash indicates no rank. The gate columns show fractions passed before
          normalization. Only the two emission columns each sum to 100% before rounding.
        </p>
        <p>
          The examples hold each bonus constant throughout the period. A 10% bonus adds 10 credited
          TAO per 100 eligible TAO. Gamma purchases and eligible burns share a setting. Gamma minted
          from stake counts once through its burn. The illustration follows the proposal’s 30-day
          maturity and 60-day decay constants. The price switch discounts moving prices by the
          estimated share of pool TAO still maturing from purchases and initial funding, capped at
          100%. Initial funding ages from the registration block, even when registration predates
          this replay. A zero matured price removes a subnet from the ranking.
        </p>
        <p>
          We include recorded burns, gamma purchases, lock changes, short sales and repayments. We
          reconstruct account balances from a stake snapshot and track transfers between accounts
          for the last 90 days. Older transfers, sales that exceed reconstructed balances,
          same-block ordering and fees make these estimates approximate. The replay excludes
          unobserved registration payments, some collateral changes and protocol trades. Small
          differences near the gate can change ranks. These controls never submit transactions.
        </p>
      </details>
    </figure>
  );
}
