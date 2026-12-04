'use client';

import clsx from 'clsx';
import {useEffect, useState} from 'react';
import type {BackendKind} from '../rails/useBackend';
import type {MockScenario, MockScenarioId} from '../rails/mock/scenarios';
import styles from '../page.module.css';

export function ScenarioPanel({
  kind,
  scenarioId,
  scenarios,
  onScenario,
  onBackend,
  pilotEnabled,
}: {
  kind: BackendKind;
  scenarioId: MockScenarioId;
  scenarios: readonly MockScenario[];
  onScenario: (id: MockScenarioId) => void;
  onBackend: (kind: BackendKind) => void;
  /** Hide Live pilot unless this deployment opted into the unofficial pilot. */
  pilotEnabled: boolean;
}) {
  // Start collapsed on narrow viewports so Connect is not covered.
  const [open, setOpen] = useState(false);
  useEffect(() => {
    if (typeof window !== 'undefined' && window.matchMedia('(min-width: 720px)').matches) {
      setOpen(true);
    }
  }, []);
  if (process.env.NODE_ENV === 'production' && kind === 'live') {
    // Hide on production live pilot unless mock is forced.
    return null;
  }

  const groups = ['happy', 'relay', 'limits', 'wallet', 'network'] as const;

  return (
    <aside className={clsx(styles.scenarioPanel, !open && styles.scenarioCollapsed)} aria-label='Dev scenarios'>
      <div className={styles.scenarioHead}>
        <button type='button' className={styles.scenarioToggle} onClick={() => setOpen((v) => !v)}>
          {open ? 'Scenarios' : 'Dev'}
        </button>
        {open && (
          <div className={styles.scenarioBackend}>
            <button
              type='button'
              className={clsx(styles.chip, kind === 'mock' && styles.chipOn)}
              onClick={() => onBackend('mock')}
            >
              Mock
            </button>
            {pilotEnabled && (
              <button
                type='button'
                className={clsx(styles.chip, kind === 'live' && styles.chipOn)}
                onClick={() => onBackend('live')}
              >
                Live pilot
              </button>
            )}
          </div>
        )}
      </div>
      {open && kind === 'mock' && (
        <div className={styles.scenarioBody}>
          {groups.map((group) => {
            const rows = scenarios.filter((s) => s.group === group);
            if (rows.length === 0) return null;
            return (
              <div key={group} className={styles.scenarioGroup}>
                <p className={styles.scenarioGroupLabel}>{group}</p>
                {rows.map((row) => (
                  <button
                    key={row.id}
                    type='button'
                    title={row.description}
                    className={clsx(styles.scenarioItem, scenarioId === row.id && styles.scenarioItemOn)}
                    onClick={() => onScenario(row.id)}
                  >
                    {row.label}
                  </button>
                ))}
              </div>
            );
          })}
          <p className={styles.scenarioHint}>
            Or open <code>?scenario=slow-relay</code>. Live pilot uses real Base USDC and
            the unofficial test caps.
          </p>
        </div>
      )}
      {open && kind === 'live' && pilotEnabled && (
        <p className={styles.scenarioHint}>
          Live pilot on Base. Real USDC. Caps: $100 escrow, $20 / message, $50 / hour.
          Switch back to Mock to explore without funds.
        </p>
      )}
      {open && !pilotEnabled && (
        <p className={styles.scenarioHint}>
          Live pilot is off for this build. Set <code>NEXT_PUBLIC_RAILS_ENV=test</code> (or{' '}
          <code>NEXT_PUBLIC_RAILS_PILOT=1</code>) to opt in.
        </p>
      )}
    </aside>
  );
}
