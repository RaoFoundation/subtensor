export interface MultisigPins {
  /** A null timepoint requires a new opening. Omit it to accept the live state. */
  expectedTimepoint?: { height: number; index: number } | null
  /** Refuse to sign under a runtime other than the one the signatories reviewed. */
  expectedSpecVersion?: number
}

export function checkSigningSpec(expected: number | undefined, actual: number | undefined): void {
  if (expected !== undefined && (!Number.isSafeInteger(expected) || expected < 0 || expected !== actual)) {
    throw new Error('runtime changed from expectedSpecVersion')
  }
}

export function checkMultisigShield(pins: MultisigPins, shielded: boolean): void {
  if (shielded && (pins.expectedTimepoint !== undefined || pins.expectedSpecVersion !== undefined)) {
    throw new Error('pinned multisig approvals must be unshielded')
  }
}
