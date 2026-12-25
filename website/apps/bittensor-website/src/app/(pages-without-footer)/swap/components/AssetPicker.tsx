'use client';

import clsx from 'clsx';
import {useMemo, useState} from 'react';
import styles from '../page.module.css';
import {serviceKey} from '../config';
import type {Holding} from '../rails/client';
import {formatUnits9, percentChange, ZERO} from '../rails/units';
import {assetKey, assetName, type Asset} from '../trade';
import {Dialog} from './Dialog';

/** A list of this length or longer gets a field to search it. */
const SEARCH_FROM = 9;

type Props = {
  assets: Asset[];
  /** The key of the asset that the form has now. */
  chosen: string | null;
  /** What the account holds of each token, by the token's address. */
  holdings: Record<string, Holding>;
  /** The credits bought for the account, by the service's account. */
  credits: Record<string, bigint>;
  onPick: (asset: Asset) => void;
  onClose: () => void;
};

/** The list of what the form can trade, with what the account holds of each. */
export function AssetPicker({assets, chosen, holdings, credits, onPick, onClose}: Props) {
  const [search, setSearch] = useState('');
  const shown = useMemo(() => {
    const wanted = search.trim().toLowerCase();
    if (!wanted) return assets;
    return assets.filter((asset) =>
      `${assetName(asset)} ${noteOf(asset)}`.toLowerCase().includes(wanted),
    );
  }, [assets, search]);

  return (
    <Dialog title='Select a token' onClose={onClose}>
      {assets.length >= SEARCH_FROM && (
        <input
          className={styles.search}
          placeholder='Search'
          aria-label='Search the list'
          autoComplete='off'
          spellCheck={false}
          value={search}
          onChange={(event) => setSearch(event.target.value)}
        />
      )}
      <ul className={styles.options}>
        {shown.map((asset) => {
          const key = assetKey(asset);
          const held = heldOf(asset, holdings, credits);
          return (
            <li key={key}>
              <button
                type='button'
                className={clsx(styles.option, key === chosen && styles.optionOn)}
                onClick={() => onPick(asset)}
              >
                <span className={styles.optionText}>
                  <span className={styles.optionName}>{assetName(asset)}</span>
                  <span className={styles.optionNote}>{noteOf(asset)}</span>
                  {held?.worth && (
                    <span className={styles.optionNote}>
                      {held.worth}
                      {held.change && (
                        <span
                          className={clsx(
                            styles.change,
                            held.change.startsWith('−') && styles.changeDown,
                          )}
                        >
                          , {held.change} since bought
                        </span>
                      )}
                    </span>
                  )}
                </span>
                {held && <span className={styles.optionHeld}>{held.amount}</span>}
              </button>
            </li>
          );
        })}
        {shown.length === 0 && <li className={styles.optionNone}>Nothing here has that name.</li>}
      </ul>
    </Dialog>
  );
}

/** One line that says what an asset is. */
function noteOf(asset: Asset): string {
  switch (asset.kind) {
    case 'token':
      return asset.token.kind === 'alpha'
        ? `${asset.token.name} · subnet ${asset.token.netuid}`
        : asset.token.name;
    case 'credits':
      return `Spent at the service when you buy · subnet ${asset.service.netuid}`;
    case 'tusd':
      return 'The dollar on Bittensor, at an account that you name';
    default: {
      const unknown: never = asset;
      return unknown;
    }
  }
}

type Held = {amount: string; worth: string | null; change: string | null};

/** What the account holds of an asset, or `null` if it holds none. */
function heldOf(
  asset: Asset,
  holdings: Record<string, Holding>,
  credits: Record<string, bigint>,
): Held | null {
  switch (asset.kind) {
    case 'token': {
      const holding = holdings[asset.token.address];
      if (!holding || holding.balance === ZERO) return null;
      const amount = formatUnits9(holding.balance);
      // A subnet's token and a basket's token grow in worth: the number of tokens stands still.
      if (holding.worth === null) return {amount, worth: null, change: null};
      const unit = asset.token.kind === 'alpha' ? 'alpha' : 'TAO';
      return {
        amount,
        worth: `worth ${formatUnits9(holding.worth)} ${unit}`,
        change: holding.principal === null ? null : percentChange(holding.principal, holding.worth),
      };
    }
    case 'credits': {
      const bought = credits[serviceKey(asset.service)] ?? ZERO;
      if (bought === ZERO) return null;
      return {amount: `${formatUnits9(bought, 2)} bought`, worth: null, change: null};
    }
    case 'tusd':
      return null;
    default: {
      const unknown: never = asset;
      return unknown;
    }
  }
}
