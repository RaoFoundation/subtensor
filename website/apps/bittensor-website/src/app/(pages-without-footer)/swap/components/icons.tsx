/** The page's few marks. Drawn, so that no icon font is needed. */

const stroke = {
  fill: 'none',
  stroke: 'currentColor',
  strokeWidth: 1.6,
  strokeLinecap: 'square' as const,
};

export function Chevron({className}: {className?: string}) {
  return (
    <svg className={className} width='10' height='10' viewBox='0 0 12 12' aria-hidden='true'>
      <path d='M2.5 4.5 6 8l3.5-3.5' {...stroke} />
    </svg>
  );
}

export function ArrowDown() {
  return (
    <svg width='12' height='12' viewBox='0 0 12 12' aria-hidden='true'>
      <path d='M6 1.5v9M2.5 7 6 10.5 9.5 7' {...stroke} />
    </svg>
  );
}

export function Cross() {
  return (
    <svg width='12' height='12' viewBox='0 0 12 12' aria-hidden='true'>
      <path d='M2.5 2.5l7 7M9.5 2.5l-7 7' {...stroke} />
    </svg>
  );
}

export type StepState = 'done' | 'active' | 'waiting' | 'failed';

/** The mark before a step of an order: a tick, a cross, or a dot. */
export function StepMark({state, className}: {state: StepState; className?: string}) {
  return (
    <svg className={className} viewBox='0 0 12 12' aria-hidden='true'>
      {state === 'done' && <path d='M2 6.5 5 9.5 10 3' {...stroke} />}
      {state === 'failed' && <path d='M3 3 9 9M9 3 3 9' {...stroke} />}
      {(state === 'active' || state === 'waiting') && (
        <circle cx='6' cy='6' r='2.5' fill='currentColor' />
      )}
    </svg>
  );
}
