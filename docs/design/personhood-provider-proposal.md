---
title: "Personhood: two changes we'd like to propose"
description: "A provider can be a contract, and unlink can take time. Notes and questions for the proof-of-personhood draft."
---

# Personhood: two changes we'd like to propose

From YANEZ, for the draft in [#3512](https://github.com/RaoFoundation/subtensor/pull/3512). The first change is here with the code. The second one is only text for now, because your answer changes how it's written. The exact wording is in the changes to `personhood-spec.md` in this same PR, and this page is the why. We can delete this page before anything is merged.

An open layer with many providers, where each subnet picks who it trusts, that's what we want too. The deposit is good against junk rows, but it comes back, so it doesn't make a provider honest. So we'd keep it the way you have it: anyone can be a provider, and every check names the one it trusts.

## 1. A provider can be a contract

That's how we were thinking about it on the call. The subnet names the provider it trusts by its contract's address, the check asks that contract about the coldkey, and that's the answer. We already have it in our contract on Bittensor. You give it a coldkey and it gives back the person's id, or zero:

```solidity
function personOf(bytes32 coldkey) external view returns (bytes32);
```

Any provider with a contract can have the same function, and the rows can stay for a provider without one.

Why it matters: a row is a copy. We'd have to write every link a second time and keep the two the same. And if we remove a signing key or stop our contract, the rows can still say yes until we revoke them or they expire. If the check asks the contract, it gets what the contract says at that block.

The spec says a provider's own contract means EVM wiring for every validator, one `eth_call` per UID, and a different interface for each provider. One shared function and one SDK read solve that, with `EthereumRuntimeRPCApi.call`, which the runtime already has.

The code for it is in this PR. The personhood reads in the SDK, and the same ones in `btcli`, take the contract's `0x` address as the attester. It's in Python, next to your reads. If the contract doesn't answer, that's an error, it's never taken as "not linked". We ran it on testnet, where it went over 214 coldkeys in one call, in about half a second, and found the one that is linked. It works on mainnet too, but nobody is linked to our contract there yet.

Only the SDK changes. The pallet and the runtime stay as they are. This can't list all the coldkeys of a provider, and it can't gate registration inside the chain. Section 4 of the spec covers both.

## 2. `unlink` can take time

In our contract a person can ask to leave at any time, but it doesn't count at once, because leaving can be used to cheat. We have two waits of 90 days, and each one is for a different trick. Say a subnet pays each person once:

- **One person, many coldkeys.** Alice links coldkey A and gets paid. She takes A off, links B, and gets paid again. A subnet that only looks at who is linked now never sees the two together. So A still counts for Alice for 90 days, as long as the link is valid. If both coldkeys are in the subnet, it sees they're the same person.
- **One coldkey, many people.** Alice links coldkey A, gets paid, and leaves. Then Carol links the same coldkey A, and it gets paid again. So once A stops counting, nobody else can link it for 90 more days.

The waits help, but they don't end it, so a subnet that pays once per person should still remember who it paid.

Why 90 days? A month is too short, and we didn't want to go longer than 90. It's our number, another provider can pick a different one.

The second wait is for each provider to keep, and ours does. The first one is what `unlink` breaks, because the row is gone at once. So the provider would put a delay on the row, and `unlink` would bring `expires_at` forward to now plus that delay, unless the row already ends sooner. It counts until then. Zero is what you have now, the chain sets the maximum, and the provider can still fix a wrong link at once with `revoke`.

We tried it on a local copy of the pallet. Its tests pass with zero, and so do three new ones for the delay. It's easier to add now, because once rows are live a new field needs a migration.

If the check asks the contract, each provider just keeps its own rule, so this one is for the providers that write rows. And neither change covers `swap_coldkey`: the link stays with the old coldkey, and the new one can have another person, or none.

## One rule we'd relax

Rule 3.3 asks the provider to check a signature or an EVM caller check from the coldkey. We'd also accept the provider's own record of who controls the wallet, but only for a smart contract wallet that is the provider's own product. It's less strict, so the provider has to say which check it uses.

In rule 3.5 we only corrected our levels. There are two, medium and high.

## Questions for you

1. Are you fine with a contract as a provider, and with `personOf` as the one function they all share?
2. For `unlink`, should each provider pick its own number, or do you want one for everyone? And what maximum makes sense to you? Ours has to fit 90 days.
3. Are you OK with the change in rule 3.3?
4. The code for the delay isn't here, because your answer to question 2 changes how it's written. If it makes sense to you, we can write it. Do you want it here, or in a separate PR?
