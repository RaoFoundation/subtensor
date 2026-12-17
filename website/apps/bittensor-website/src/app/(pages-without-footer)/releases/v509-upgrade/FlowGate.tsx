'use client';

import {useState} from 'react';
import replay from './replay.json';
import s from './flow.module.css';

// Frozen, aggregate inputs only. Rows are [netuid, credited TAO estimate, moving price] in flow order.
const count = replay.length;
const midpoint = 48;
const bar = replay.map((row) => row[2]).sort((a, b) => b - a)[midpoint - 1];
const priceWeights = replay.map(([, , p]) => p / (1 + (bar / p) ** 3));
const sum = (xs: number[]) => xs.reduce((a, b) => a + b, 0);
const priceTotal = sum(priceWeights);
const pct = (x: number) => (x > 0 && x < 0.0001 ? '<0.01%' : (100 * x).toFixed(2) + '%');
const x = (rank: number) => (100 * (rank - 1)) / (count - 1);
const ranks = [1, 28, 48, 68, 100, count];

export function FlowGate() {
  const [rank, select] = useState(midpoint);
  const [temperature, setTemperature] = useState(9.07);
  const [all, expand] = useState(false);
  const gate = (r: number) => 1 / (1 + Math.exp((r - midpoint) / temperature));
  const weights = replay.map(([, , p], i) => p * gate(i + 1));
  const total = sum(weights);
  const rows = replay.map(([id, flow], i) => ({
    id,
    flow,
    rank: i + 1,
    price: priceWeights[i] / priceTotal,
    share: weights[i] / total,
  }));
  const current = rows[rank - 1];
  const curve = rows.map((r) => x(r.rank) + ',' + (100 - 100 * gate(r.rank))).join(' ');
  const visible = all ? rows : rows.filter((r) => ranks.includes(r.rank) || r.rank === rank);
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
          Price gate<strong>{pct(current.price)}</strong>
        </div>
        <div>
          Flow gate<strong>{pct(current.share)}</strong>
        </div>
      </div>
      <p>
        Lower the temperature for a sharper cutoff. Raise it for a gentler slope. Rank 48 always
        passes half its price weight. Select a subnet or drag through the ranks. The curve shows the
        fraction of its price weight that passes. The last two columns compare its share of total
        emission under each rule.
      </p>
      <table>
        <caption>Stake trades only · 30-day estimate ending December 15, 2026</caption>
        <thead>
          <tr>
            <th>Rank</th>
            <th>Subnet</th>
            <th>Credited TAO</th>
            <th>Price gate</th>
            <th>Flow gate</th>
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
              <td>{pct(r.price)}</td>
              <td>{pct(r.share)}</td>
            </tr>
          ))}
        </tbody>
      </table>
      <button type='button' aria-expanded={all} onClick={() => expand(!all)}>
        {all ? 'Show sample' : 'Show all ' + count + ' subnets'}
      </button>
      <details>
        <summary>Method and limitations</summary>
        <p>
          This illustration uses historical stake trades from blocks 9,515,821 through 9,731,771,
          with a fixed moving price and eligibility snapshot. Both columns divide the same budget
          among the same 132 subnets. The price gate uses the 48th price and exponent 3. The flow
          gate uses rank 48, the selected temperature and no price discount.
        </p>
        <p>
          Each purchase starts pending. We decay net trades over 60 days and mature purchases over
          30 days, using exponential time constants. Sales remove pending amounts in proportion to
          alpha sold. We reconstruct balances and carry pending amounts across matched transfers.
          Incomplete matches and balance estimates can shift ranks. The sample omits separate gamma,
          burn, conviction and lending adjustments. It illustrates the mechanism and cannot predict
          live payouts.
        </p>
      </details>
    </figure>
  );
}
