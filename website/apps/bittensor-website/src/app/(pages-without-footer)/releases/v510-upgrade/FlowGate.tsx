'use client';

import {useRef, useState} from 'react';
import replay from './replay.json';
import s from './flow.module.css';

// End-of-window values projected using the 510 clocks. Only aggregate amounts leave the replay.
// Rows: subnet, price, base credit, burn, decaying lock, perpetual lock, liquid stake.
// The final four columns are the incremental TAO at a 100% bonus held throughout the window.
const {rows: sample, midpoint, emissionRao: priceWeights} = replay;
const count = sample.length;
const labels = ['Gamma & alpha burns', 'Decaying locks', 'Perpetual locks', 'Liquid stake'];
// SubnetTaoInEmission + SubnetExcessTao at replay.block, aligned with sample.
const sum = (xs: number[]) => xs.reduce((a, b) => a + b, 0);
const priceTotal = sum(priceWeights);
const pct = (x: number) => (x > 0 && x < 0.0001 ? '<0.01%' : (100 * x).toFixed(2) + '%');
const x = (rank: number) => (100 * (rank - 1)) / (count - 1);
const ranks = [1, 28, 48, 68, 100, count];

const columns = [
  ['rank', 'Rank', ''],
  ['id', 'Subnet', ''],
  ['flow', 'Credited TAO', ''],
  ['p', 'Moving price', 'TAO / alpha'],
  ['effective', 'Emission price', 'TAO / alpha'],
  ['price', 'Current emission %', 'Price gate'],
  ['share', 'Proposed emission %', 'Flow gate'],
] as const;
type SortKey = (typeof columns)[number][0];

const zero = labels.map(() => 0);
const initialT = 50;

// Registration funding ages on the same two clocks as pending purchases.
// It only affects the emission price, never the credited-flow score.
function pendingFunding(i: number) {
  const [funding, registered] = replay.funding[i];
  const age = replay.block - registered;
  return funding * Math.exp(-age / 432000 - age / 216000);
}
function matureFraction(i: number) {
  const [pending, reserve] = replay.poolBalances[i];
  return reserve > 0 ? Math.max(0, 1 - (pending + pendingFunding(i)) / reserve) : 0;
}
function calculate(bonus: number[], temperature: number, matureOnly: boolean) {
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
    .sort((a, b) => b.flow - a.flow || a.id - b.id);
  const weighted = sorted.map(
    (r, i) => r.effective / (1 + Math.exp((i + 1 - midpoint) / temperature)),
  );
  const total = sum(weighted);
  return sorted.map((r, i) => ({...r, rank: i + 1, share: weighted[i] / total}));
}
const baseline = calculate(zero, initialT, true);
const original = new Map(baseline.map((r) => [r.id, r]));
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
  const rows = calculate(bonus, temperature, matureOnly);
  const current = rows.find((r) => r.id === subnet)!;
  const rank = current.rank;
  const select = (position: number) => setSubnet(rows[position - 1].id);
  const before = original.get(subnet)!;
  const changed = rows.filter((r) => original.get(r.id)!.rank !== r.rank).length;
  const rescored = rows.filter((r) => original.get(r.id)!.flow !== r.flow).length;
  const gate = (r: number) => 1 / (1 + Math.exp((r - midpoint) / temperature));
  const curve = rows.map((r) => x(r.rank) + ',' + (100 - 100 * gate(r.rank))).join(' ');
  const visible = (
    all ? [...rows] : rows.filter((r) => ranks.includes(r.rank) || r.rank === rank)
  ).sort((a, b) => (sort.ascending ? 1 : -1) * (a[sort.key] - b[sort.key]) || a.id - b.id);
  return (
    <figure className={s.panel}>
      <figcaption>How much price weight passes?</figcaption>
      <div className={s.controls}>
        <label>
          Subnet{' '}
          <select value={rank} onChange={(e) => select(Number(e.target.value))}>
            {[...rows]
              .sort((a, b) => a.id - b.id)
              .map((r) => (
                <option value={r.rank} key={r.id}>
                  SN{r.id}
                </option>
              ))}
          </select>
        </label>
        <div className={s.temperature}>
          <label>
            Temperature (T) · {temperature.toFixed(2)} ranks
            <input
              aria-label='Gate temperature'
              type='range'
              min={1}
              max={50}
              step={0.01}
              value={temperature}
              onChange={(e) => setTemperature(Number(e.target.value))}
            />
          </label>
          <div>
            <span>Sharper</span>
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
            <span>Softer</span>
          </div>
        </div>
      </div>
      <div className={s.adjustment}>
        <label>
          <input
            type='checkbox'
            checked={matureOnly}
            onChange={(e) => setMatureOnly(e.target.checked)}
          />{' '}
          Use mature-only price
        </label>
        <div>SN{current.id} · TAO per alpha</div>
        <div>
          Moving price <strong>{current.p.toFixed(6)}</strong>
        </div>
        <div>
          Emission price <strong>{current.effective.toFixed(6)}</strong>
        </div>
        <div>
          Pending purchases <strong>{current.pendingBuys.toFixed(2)} TAO</strong>
        </div>
        <div>
          Pending initial funding <strong>{current.pendingSeed.toFixed(2)} TAO</strong>
        </div>
      </div>
      <div className={s.examples}>
        <button
          type='button'
          onClick={() => {
            setBonus([50, 0, 0, 0]);
            setTemperature(initialT);
            setSubnet(132);
          }}
        >
          Try a burn bonus (+50%)
        </button>
        <button
          type='button'
          onClick={() => {
            setBonus([0, 0, 50, 0]);
            setTemperature(initialT);
            setSubnet(9);
          }}
        >
          Try a perpetual lock bonus (+50%)
        </button>
        <button
          type='button'
          onClick={() => {
            setBonus(zero);
            setMatureOnly(true);
            setTemperature(initialT);
          }}
        >
          Reset settings
        </button>
      </div>
      <div className={s.plot} aria-hidden='true'>
        {[0, 50, 100].map((v) => (
          <div key={v} className={s.grid} style={{bottom: v + '%'}}>
            <span>{v}%</span>
          </div>
        ))}
        <svg viewBox='0 0 100 100' preserveAspectRatio='none'>
          <polygon points={'0,100 ' + curve + ' 100,100'} fill='#d1516812' />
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
        {ranks.map((r) => (
          <span className={s.tick} key={r} style={{left: x(r) + '%'}}>
            {r}
          </span>
        ))}
      </div>
      <label className={s.slider}>
        Credited flow rank · {rank} of {count}
        <input
          type='range'
          min={1}
          max={count}
          value={rank}
          onChange={(e) => select(Number(e.target.value))}
        />
      </label>
      <div className={s.stats} aria-live='polite'>
        <div>
          SN{current.id} · TAO<strong>{current.flow.toFixed(1)}</strong>
        </div>
        <div>
          Passes<strong>{(100 * gate(rank)).toFixed(1)}%</strong>
        </div>
        <div>
          Current emission<strong>{pct(current.price)}</strong>
        </div>
        <div>
          Proposed emission<strong>{pct(current.share)}</strong>
        </div>
      </div>
      <p className={s.comparison}>
        Initial → selected · SN{current.id} · Rank {before.rank} → {rank} · Flow gate share{' '}
        {pct(before.share)} → {pct(current.share)}
      </p>
      <p>
        Across {count} subnets, {rescored} change credited flow and {changed} change rank compared
        with the initial settings. A bonus changes the gate only when it changes the order.
        Temperature changes the curve while keeping the order fixed.
      </p>
      <div className={s.tableBox} ref={tableBox}>
        <table>
          <caption>
            Share of subnet emission per block · December 17, 2026. Proposed shares use up to 376
            days of history. Select a column to sort all subnets.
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
              <tr key={r.id} className={r.rank === rank ? s.selected : undefined}>
                <td>{r.rank}</td>
                <th scope='row'>
                  <button type='button' onClick={() => select(r.rank)}>
                    SN{r.id}
                  </button>
                </th>
                <td>{r.flow.toFixed(1)}</td>
                <td>{r.p.toFixed(6)}</td>
                <td>{r.effective.toFixed(6)}</td>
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
          We replay purchases and sales indexed by TaoStats from block 7,036,201 through 9,743,586.
          For newer subnets, the replay starts at their latest registration. Each subnet starts with
          zero flow credit. This estimates how the gate looks after history builds. The upgrade
          itself starts with empty counters. Current shares use each subnet’s recorded TAO injection
          plus excess TAO, divided by the total across all 133 subnets at the final block. Proposed
          shares use the same eligible subnets and moving prices with the simulated flow gate
          centered at rank 48. Each column sums to 100% before rounding.
        </p>
        <p>
          The examples hold each bonus constant throughout the period. A 10% bonus adds 10 credited
          TAO per 100 eligible TAO. Gamma purchases and eligible burns share a setting. Gamma minted
          from stake counts once through its burn. The illustration follows the proposal’s 30-day
          maturity and 60-day decay constants. The price switch discounts moving prices by the
          estimated share of pool TAO still maturing from purchases and initial funding, capped at
          100%. Initial funding ages from the registration block, even when registration predates
          this replay. It leaves the flow ranking unchanged.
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
