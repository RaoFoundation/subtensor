"""Post-quantum and rotating consensus authority diagnostics."""

DESCRIPTIONS: dict[str, str] = {
    "EmptyAuthorities": (
        "An Aura or GRANDPA authority set must contain at least one validator. "
        "Supply a non-empty list of valid 32-byte authority IDs."
    ),
    "DuplicateAuthority": (
        "The submitted authority list contains duplicate 32-byte authority IDs. "
        "Deduplicate entries before submitting."
    ),
    "InvalidDescriptor": (
        "The wallet RegistrationDescriptor is unsupported, has a zero commitment, uses an "
        "invalid stateless/rotating algorithm profile, or does not match the authority ID. "
        "Supply a valid Bittensor Classical (v1, 32-byte commitment), MlDsa65 (v2, 64-byte "
        "commitment), or Falcon (v2, 64-byte commitment) RegistrationDescriptor."
    ),
    "InvalidPublicKey": (
        "The supplied consensus public key failed profile length/encoding validation or did not "
        "match the descriptor's key commitment. Re-export the public key via "
        "`node-subtensor key inspect --scheme <profile>`."
    ),
    "ZeroAuthorityWeight": (
        "Every GRANDPA authority must have a strictly positive voting weight. "
        "Set `weight >= 1` for each validator entry."
    ),
    "GrandpaChangePending": (
        "A GRANDPA authority-set change is already pending enactment in this block "
        "(PqConsensus.PendingGrandpaEnactment). Wait for the next block before scheduling another."
    ),
    "CounterOverflow": (
        "The GRANDPA set_id or validator key generation counter reached its u64 maximum. "
        "Further advancement requires a runtime governance intervention."
    ),
    "UnknownAuthority": (
        "The target 32-byte authority_id is not registered or present in the active authority "
        "set. Query Aura.Authorities, Grandpa.Authorities, PqConsensus.AuraRecords, or "
        "PqConsensus.GrandpaRecords to verify active IDs."
    ),
    "NotController": (
        "The transaction origin is not the validator's registered controller account in "
        "PqConsensus.ValidatorControllers. Sign with the assigned controller wallet."
    ),
    "NotRotatingProfile": (
        "Advancing key generation applies only to rotating GRANDPA profiles (tags 1, 3, 4, 6, 8). "
        "Fixed quantum keys use `rotate_controller_consensus_key` or `AdminUtils` to swap keys."
    ),
    "InvalidProofOfPossession": (
        "The Proof of Possession failed cryptographic verification or did not match the expected "
        "authority_id, role, profile, generation, or committed public key."
    ),
    "DuplicateEquivocationReport": (
        "An equivocation report for this `(set_id, authority_id)` is already recorded in "
        "PqConsensus.ReportedEquivocations."
    ),
    "AuthorityAlreadyExists": (
        "A consensus key with this 32-byte authority_id already exists in "
        "Aura.Authorities, Grandpa.Authorities, PqConsensus.AuraRecords, or "
        "PqConsensus.GrandpaRecords. Generate a fresh key seed or different profile."
    ),
}
