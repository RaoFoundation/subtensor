'use client';

/**
 * Chooses mock or live backend from the URL and build config.
 *
 * The real-USDC pilot is never enabled by a bare `?backend=live` on an unconfigured
 * mainnet build. Pilot writes require an explicit deployment opt-in:
 * `NEXT_PUBLIC_RAILS_ENV=test|local` (or `NEXT_PUBLIC_RAILS_PILOT=1` for local checks).
 */

import {useEffect, useMemo, useState} from 'react';
import {
  mockConfig,
  pilotConfig,
  railsConfig,
  type RailsConfig,
} from '../config';
import {createMockBackend, type MockBackend} from './mock/backend';
import {scenarioFromSearch} from './mock/store';
import {MOCK_SCENARIOS, scenarioById, type MockScenarioId} from './mock/scenarios';
import {openRails, type Rails} from './client';

export type BackendKind = 'mock' | 'live';

export type SwapBackend = {
  kind: BackendKind;
  config: RailsConfig;
  mock: MockBackend | null;
  rails: Rails | null;
  scenarioId: MockScenarioId;
  setScenario: (id: MockScenarioId) => void;
  setBackend: (kind: BackendKind) => void;
  /** True only when this build opted into the unofficial pilot / local rig. */
  pilotEnabled: boolean;
  scenarios: typeof MOCK_SCENARIOS;
};

/** Deployment must opt in before the page can write to the real-USDC pilot. */
export function pilotWritesEnabled(config: RailsConfig = railsConfig): boolean {
  if (config.mode === 'test' || config.mode === 'local') return true;
  if (process.env.NEXT_PUBLIC_RAILS_PILOT === '1') return true;
  return false;
}

function readBackendParam(): BackendKind | null {
  if (typeof window === 'undefined') return null;
  const value = new URLSearchParams(window.location.search).get('backend');
  if (value === 'mock' || value === 'live') return value;
  return null;
}

function writeParam(key: string, value: string | null) {
  if (typeof window === 'undefined') return;
  const url = new URL(window.location.href);
  if (value === null) url.searchParams.delete(key);
  else url.searchParams.set(key, value);
  window.history.replaceState({}, '', url.toString());
}

export function useSwapBackend(): SwapBackend {
  const pilotEnabled = pilotWritesEnabled(railsConfig);
  const buildDefault: BackendKind =
    railsConfig.mode === 'mock' || !pilotEnabled
      ? 'mock'
      : railsConfig.mode === 'test' || railsConfig.mode === 'local'
        ? 'live'
        : 'mock';

  const [kind, setKind] = useState<BackendKind>(buildDefault);
  const [scenarioId, setScenarioId] = useState<MockScenarioId>('happy-alpha');
  const [ready, setReady] = useState(false);

  useEffect(() => {
    const fromUrl = readBackendParam();
    const scenario = scenarioFromSearch(window.location.search);
    if (fromUrl === 'mock') setKind('mock');
    else if (fromUrl === 'live' && pilotEnabled) setKind('live');
    else if (fromUrl === 'live' && !pilotEnabled) {
      // Ignore live opt-in attempts on unconfigured mainnet builds.
      setKind('mock');
      writeParam('backend', 'mock');
    }
    setScenarioId(scenario);
    setReady(true);
  }, [pilotEnabled]);

  const config = useMemo<RailsConfig>(() => {
    if (kind === 'mock') return mockConfig;
    if (!pilotEnabled) return mockConfig;
    if (railsConfig.mode === 'test' || railsConfig.mode === 'local') return railsConfig;
    // Local opt-in via NEXT_PUBLIC_RAILS_PILOT=1 uses the baked pilot addresses.
    if (process.env.NEXT_PUBLIC_RAILS_PILOT === '1') return pilotConfig;
    return mockConfig;
  }, [kind, pilotEnabled]);

  const mock = useMemo(() => {
    if (kind !== 'mock') return null;
    return createMockBackend(config, scenarioId);
    // Recreate when scenario changes so timings/balances reset cleanly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [kind, config, scenarioId]);

  const rails = useMemo(() => {
    if (kind === 'mock' || !pilotEnabled) return null;
    return openRails(config);
  }, [kind, config, pilotEnabled]);

  const [, bump] = useState(0);
  useEffect(() => {
    if (!mock) return;
    return mock.subscribe(() => bump((n) => n + 1));
  }, [mock]);

  const setScenario = (id: MockScenarioId) => {
    const next = scenarioById(id).id;
    setScenarioId(next);
    writeParam('scenario', next);
    mock?.setScenario(next);
  };

  const setBackend = (next: BackendKind) => {
    if (next === 'live' && !pilotEnabled) return;
    setKind(next);
    writeParam('backend', next);
    if (next === 'mock') writeParam('scenario', scenarioId);
  };

  if (!ready && typeof window === 'undefined') {
    return {
      kind: buildDefault,
      config: buildDefault === 'mock' ? mockConfig : railsConfig,
      mock: null,
      rails: null,
      scenarioId: 'happy-alpha',
      setScenario: () => undefined,
      setBackend: () => undefined,
      pilotEnabled,
      scenarios: MOCK_SCENARIOS,
    };
  }

  return {
    kind,
    config,
    mock,
    rails,
    scenarioId,
    setScenario,
    setBackend,
    pilotEnabled,
    scenarios: MOCK_SCENARIOS,
  };
}
