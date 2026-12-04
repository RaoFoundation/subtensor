'use client';

/**
 * Chooses mock or live backend from the URL (`?backend=mock|live`) and build config.
 * Mock is the default for local exploration.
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
  scenarios: typeof MOCK_SCENARIOS;
};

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
  const buildDefault: BackendKind = railsConfig.mode === 'mock' ? 'mock' : 'live';
  const [kind, setKind] = useState<BackendKind>(buildDefault);
  const [scenarioId, setScenarioId] = useState<MockScenarioId>('happy-alpha');
  const [ready, setReady] = useState(false);

  useEffect(() => {
    const fromUrl = readBackendParam();
    const scenario = scenarioFromSearch(window.location.search);
    if (fromUrl) setKind(fromUrl);
    setScenarioId(scenario);
    setReady(true);
  }, []);

  const config = useMemo<RailsConfig>(() => {
    if (kind === 'mock') return mockConfig;
    // Live: prefer build-time test/local config, else the hardcoded pilot.
    if (railsConfig.mode === 'test' || railsConfig.mode === 'local') return railsConfig;
    return pilotConfig;
  }, [kind]);

  const mock = useMemo(() => {
    if (kind !== 'mock') return null;
    return createMockBackend(config, scenarioId);
    // Recreate when scenario changes so timings/balances reset cleanly.
    // eslint-disable-next-line react-hooks/exhaustive-deps
  }, [kind, config, scenarioId]);

  const rails = useMemo(() => {
    if (kind === 'mock') return null;
    return openRails(config);
  }, [kind, config]);

  // Force a re-render when mock state changes.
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
    setKind(next);
    writeParam('backend', next);
    if (next === 'mock') writeParam('scenario', scenarioId);
  };

  // Avoid SSR mismatch: until mounted, report build default.
  if (!ready && typeof window === 'undefined') {
    return {
      kind: buildDefault,
      config: buildDefault === 'mock' ? mockConfig : railsConfig,
      mock: null,
      rails: null,
      scenarioId: 'happy-alpha',
      setScenario: () => undefined,
      setBackend: () => undefined,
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
    scenarios: MOCK_SCENARIOS,
  };
}
