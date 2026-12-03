"""Post-quantum and rotating consensus authority diagnostics."""

DESCRIPTIONS: dict[str, str] = {
    "EmptyAuthorities": (
        "A PQ/rotating Aura or GRANDPA authority set must contain at least one validator. "
        "Supply a non-empty list of valid consensus authority descriptors."
    ),
    "DuplicateAuthority": (
        "The submitted PQ/rotating authority list contains duplicate 32-byte authority IDs. "
        "Deduplicate entries by descriptor authority_id before submitting."
    ),
    "InvalidDescriptor": (
        "The consensus key descriptor version, role, or initial commitment is invalid. "
        "Verify version == 1, the expected Aura/Grandpa role, and a nonzero 64-byte commitment."
    ),
    "InvalidPublicKey": (
        "The supplied consensus public key failed profile length/encoding validation or did not "
        "match the descriptor's key commitment. Re-export the public key from `pq-key inspect`."
    ),
    "RotatingAuraMustNotDiscloseInitialKey": (
        "Rotating Aura authority registration must set `public_key = None` so generation-0 keys "
        "stay hidden until first block authoring. Pass only the descriptor commitment."
    ),
    "InvalidFixedProfileInput": (
        "Fixed quantum profiles require an explicit generation-0 public key and must omit "
        "`next_commitment` rotation fields. Check the profile tag and registration input."
    ),
    "ZeroAuthorityWeight": (
        "Every PQ/rotating GRANDPA authority must have a strictly positive voting weight. "
        "Set `weight >= 1` for each validator entry."
    ),
    "GrandpaChangePending": (
        "A PQ/rotating GRANDPA authority-set change is already scheduled in "
        "PqConsensus.PendingGrandpaChange. Wait for it to enact before scheduling another change."
    ),
    "CounterOverflow": (
        "The PQ GRANDPA set_id or validator key generation counter reached its u64 maximum. "
        "Further advancement requires a runtime governance intervention."
    ),
    "UnknownAuthority": (
        "The target 32-byte authority_id is not registered in the active PqConsensus authority "
        "set. Query PqConsensus.AuraRecords or PqConsensus.GrandpaRecords to verify active IDs."
    ),
    "NotController": (
        "The transaction origin is not the validator's registered controller account in "
        "PqConsensus.ValidatorControllers. Sign with the assigned controller wallet."
    ),
    "NotRotatingProfile": (
        "Advancing key generation applies only to rotating GRANDPA profiles (tags 1, 3, 4, 6, 8). "
        "Fixed quantum keys use `rotate_controller_consensus_key` to replace the authority."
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
        "The new consensus descriptor derives an authority_id that already exists in the active "
        "set. Generate a fresh key seed or different profile before rotating."
    ),
}
