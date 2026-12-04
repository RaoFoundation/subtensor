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
        "The consensus key descriptor version, role, profile, initial commitment, or off-curve "
        "authority ID check failed. Verify version == 1, the expected Aura/Grandpa role, a "
        "nonzero 64-byte commitment, and an off-curve authority_id."
    ),
    "InvalidPublicKey": (
        "The supplied consensus public key failed profile length/encoding validation or did not "
        "match the descriptor's key commitment. Re-export the public key via "
        "`node-subtensor key inspect --scheme <profile>`."
    ),
    "RotatingAuraMustNotDiscloseInitialKey": (
        "Rotating Aura authority registration must set `public_key = None` so generation-0 keys "
        "stay hidden until first block authoring. Pass only the descriptor commitment."
    ),
    "InvalidFixedProfileInput": (
        "Fixed quantum profile registration requires an explicit generation-0 public key and must "
        "omit `next_commitment` rotation fields. Note that fixed quantum keys also work "
        "statelessly in Aura and GRANDPA without calling `register_consensus_key`."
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
        "An equivocation report for this `(set_id, round, authority_id)` is already recorded in "
        "PqConsensus.ReportedEquivocations."
    ),
    "AuthorityAlreadyExists": (
        "A consensus key with this 32-byte authority_id is already registered in "
        "PqConsensus.AuraRecords or PqConsensus.GrandpaRecords. Generate a fresh key seed or "
        "different profile before registering or rotating."
    ),
    "AuthorityAlreadyActive": (
        "Cannot register a consensus key whose 32-byte authority_id is already active in "
        "Aura.Authorities or Grandpa.Authorities. Register rotating keys before swapping them in."
    ),
}
