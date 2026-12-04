/**
 * Accounts on Bittensor, as the page needs them: an address that a person pastes becomes
 * the 32 bytes that an order names, and the storage key of what the account holds.
 */

import {blake2b} from '@noble/hashes/blake2b';
import {getBytes, hexlify} from 'ethers';

const ALPHABET = '123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz';
const CHECKSUM_PREFIX = new TextEncoder().encode('SS58PRE');
const ZERO = BigInt(0);
const BASE = BigInt(58);
const BYTE = BigInt(256);

/** The bytes that a base-58 text stands for, or `null` if it is not base-58. */
function base58(text: string): Uint8Array | null {
  let value = ZERO;
  for (const character of text) {
    const digit = ALPHABET.indexOf(character);
    if (digit < 0) return null;
    value = value * BASE + BigInt(digit);
  }
  const bytes: number[] = [];
  for (; value > ZERO; value /= BYTE) bytes.unshift(Number(value % BYTE));
  // Each leading "1" is a zero byte.
  for (const character of text) {
    if (character !== '1') break;
    bytes.unshift(0);
  }
  return Uint8Array.from(bytes);
}

/**
 * The account of an SS58 address, as 32 bytes in hex, or `null` if the text is not an
 * address. The address carries a checksum: a mistyped address is not an address.
 */
export function accountOf(address: string): `0x${string}` | null {
  const bytes = base58(address.trim());
  // One byte of prefix, the account, and two bytes of checksum.
  if (!bytes || bytes.length !== 35 || bytes[0] >= 64) return null;
  const body = bytes.slice(0, 33);
  const digest = blake2b(Uint8Array.from([...CHECKSUM_PREFIX, ...body]), {dkLen: 64});
  if (digest[0] !== bytes[33] || digest[1] !== bytes[34]) return null;
  return hexlify(body.slice(1)) as `0x${string}`;
}

/**
 * The storage key of the tUSD that `account` holds: the map `Tusd.Balances`, whose keys
 * are the account after 16 bytes of its Blake2 hash. The first 32 bytes name the pallet
 * and the map (`twox128("Tusd")`, `twox128("Balances")`).
 */
const TUSD_BALANCES = '0xb5d2435dfd464df1786b89e321ac57a6c2261276cc9d1f8598ea4b6a74b15c2f';

export function tusdBalanceKey(account: string): string {
  const bytes = getBytes(account);
  return TUSD_BALANCES + hexlify(blake2b(bytes, {dkLen: 16})).slice(2) + hexlify(bytes).slice(2);
}

/** A little-endian number, as the hub stores a balance. An empty value is zero. */
export function littleEndian(value: string | null): bigint {
  if (!value) return ZERO;
  let total = ZERO;
  for (const byte of [...getBytes(value)].reverse()) total = total * BYTE + BigInt(byte);
  return total;
}
