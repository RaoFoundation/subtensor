"""Multisig accounts: sign a call with an M-of-N signer set.

A ``Multisig`` is a plain description of a signer set (its signatories and the
threshold of approvals needed) plus its deterministic on-chain address. It is the
signing counterpart to a call: any call — a transfer, a ``Sudo.sudo`` runtime
upgrade, a batch — can be dispatched by a multisig instead of a single key.

Each signatory calls :meth:`approve` with the *same* call. The first N-1
approvals are recorded on-chain; the Nth reaches the threshold and executes the
inner call atomically. The address is where the account's funds live (fund it,
query its balance) and, for governance, is the account that holds sudo.
"""

from __future__ import annotations

import asyncio
from dataclasses import dataclass
from typing import TYPE_CHECKING, Any, Optional

from ._generated import calls as generated_calls
from ._generated import constants as generated_constants
from ._generated import storage as generated_storage
from ._policy import evaluate_policy
from .account_mode import multisig_call, warn_legacy_mldsa
from .result import ChainError, ErrorCode
from .settings import MEV_SHIELD_ERA_PERIOD
from .signing import WalletLike, public_view, resolve_signer
from .sp_core import ss58_decode

if TYPE_CHECKING:
    from .client import Client


class MultisigFundingError(ChainError):
    """Raised before submission when the signer cannot pay for a multisig approval.

    The opening approval reserves ``DepositBase + threshold * DepositFactor``
    from the signer on top of the transaction fee (the deposit is returned when
    the operation executes or is cancelled); failing client-side keeps the
    exact funding requirement in the diagnostic instead of the chain's bare
    "cannot cover the transaction fee".
    """

    def __init__(self, message: str, *, fund_help: str):
        super().__init__(message, code=ErrorCode.INSUFFICIENT_BALANCE)
        self.fund_help = fund_help

    @property
    def remediation(self) -> str:
        return self.fund_help


def _tao(rao: int) -> str:
    """Exact τ display with trailing zeros trimmed (``τ0.2808``)."""
    whole, frac = divmod(int(rao), 10**9)
    text = f"{whole}.{frac:09d}".rstrip("0").rstrip(".")
    return f"τ{text}"


def _tao_ceil(rao: int, decimals: int = 3) -> str:
    """τ amount rounded UP to ``decimals`` places, for suggested funding."""
    step = 10 ** (9 - decimals)
    units = -(-int(rao) // step)
    whole, frac = divmod(units, 10**decimals)
    text = f"{whole}.{frac:0{decimals}d}".rstrip("0").rstrip(".")
    return f"τ{text}"


async def multisig_deposit_rao(substrate, threshold: int) -> int:
    """The deposit the opener reserves: ``DepositBase + threshold * DepositFactor``."""
    base, factor = await asyncio.gather(
        substrate.constant(*generated_constants.Multisig.DepositBase),
        substrate.constant(*generated_constants.Multisig.DepositFactor),
    )
    return int(
        evaluate_policy(
            "transaction.multisig_deposit",
            {"base": int(base), "threshold": threshold, "factor": int(factor)},
        )
    )


def merge_approval_metadata(*parts: dict) -> dict:
    """Merge composed-call metadata without losing nested approval obligations."""
    merged: dict = {}
    approvals = []
    for part in parts:
        merged.update(part)
        if part.get("multisig_defers_inner"):
            approvals = []
            # Keep the eventual permanent spend in policy/preview metadata,
            # but this approval does not dispatch the inner pure creation.
            if "pure_proxy_reserves" in merged:
                merged["pure_proxy_reserves"] = {}
        approvals.extend(part.get("multisig_approvals", []))
    if approvals:
        merged["multisig_approvals"] = approvals
    return merged


async def _free_balance_rao(substrate, ss58: str) -> int:
    account = await substrate.query(*generated_storage.System.Account, [ss58])
    if not account:
        return 0
    return int(account["data"]["free"])


def _signer_display(ss58: str, label: Optional[str]) -> str:
    if label and label != ss58:
        return f"{ss58} ({label})"
    return ss58


def _funding_error(
    *,
    signer_ss58: str,
    signer_label: Optional[str],
    free_rao: int,
    fee_rao: int,
    deposit_rao: int,
    retained_rao: int = 0,
) -> MultisigFundingError:
    display = _signer_display(signer_ss58, signer_label)
    # Suggest the deposit plus twice the estimated fee so fee-estimate drift
    # cannot leave the account short a second time.
    amount = _tao_ceil(max(deposit_rao + retained_rao + 2 * fee_rao - free_rao, 0))
    # The message carries the bare ss58 (the CLI decorates known addresses
    # with local names itself); the help line spells out ``ss58 (name)``.
    if deposit_rao:
        message = (
            "the signing account cannot cover the multisig deposit plus the "
            f"transaction fee: {signer_ss58} holds {_tao(free_rao)} free, but "
            f"opening this operation reserves a {_tao(deposit_rao)} deposit on "
            f"top of a ~{_tao(fee_rao)} fee"
        )
        fund_help = f"fund {display} with ≥ {amount} — the deposit is returned when the op executes"
    else:
        message = (
            "the signing account cannot cover the transaction fee: "
            f"{signer_ss58} holds {_tao(free_rao)} free, but this approval "
            f"costs a ~{_tao(fee_rao)} fee"
        )
        fund_help = f"fund {display} with ≥ {amount}"
    if retained_rao:
        message += f"; {_tao(retained_rao)} must remain free for the existential deposit or freeze"
    return MultisigFundingError(message, fund_help=fund_help)


async def check_multisig_funds(
    substrate,
    *,
    signer_ss58: str,
    threshold: int,
    opening: bool,
    outer_call: Any = None,
    fee_keypair: Any = None,
    signer_label: Optional[str] = None,
    shielded: bool = False,
) -> None:
    """Fail early when the signer cannot pay for a multisig approval.

    An opening approval reserves the multisig deposit from the signer on top
    of the fee; later approvals only pay the fee. Plain submissions keep the
    legacy best-effort check. Shield must quote the deposit, both fees and
    retained balance before signing, or refuse to risk a post-carrier shortfall.
    """
    try:
        deposit = 0
        if opening and threshold >= 2:
            deposit = await multisig_deposit_rao(substrate, threshold)
        fee = 0
        if outer_call is not None and fee_keypair is not None:
            fee = int((await substrate.estimate_fee(outer_call, fee_keypair)).rao)
        if shielded:
            from .executor import estimate_shielded_carrier_fee

            fee += (
                await estimate_shielded_carrier_fee(
                    substrate, fee_keypair or signer_ss58, outer_call
                )
            ).rao
            account = await substrate.query(*generated_storage.System.Account, [signer_ss58])
            data = (account or {}).get("data") or {}
            minimum = int(await substrate.constant("Balances", "ExistentialDeposit"))
            retained = max(minimum, int(data.get("frozen", 0)))
            free = int(data.get("free", 0))
        else:
            retained = 0
            free = await _free_balance_rao(substrate, signer_ss58)
        if deposit == 0 and fee == 0:
            return
    except Exception as error:
        if shielded:
            raise ChainError(
                f"could not quote complete shielded multisig approval: {error}"
            ) from error
        return
    if evaluate_policy(
        "transaction.multisig_funding",
        {"free": free, "deposit": deposit, "fee": fee, "retained": retained},
    )["affordable"]:
        return
    raise _funding_error(
        signer_ss58=signer_ss58,
        signer_label=signer_label,
        free_rao=free,
        fee_rao=fee,
        deposit_rao=deposit,
        retained_rao=retained,
    )


# Covers the fee when only the deposit is known (finney fees are well under this).
_FEE_ALLOWANCE_RAO = 5_000_000


async def multisig_opening_shortfall(
    substrate, *, signer_ss58: str, threshold: int
) -> Optional[str]:
    """Warning text when the signer cannot cover an opening deposit, or None.

    The cheap variant of :func:`check_multisig_funds` for pre-confirm warnings:
    no call is available yet, so it compares the free balance against the
    deposit alone (with a small fee allowance in the suggested amount).
    """
    if threshold < 2:
        return None
    try:
        deposit = await multisig_deposit_rao(substrate, threshold)
        free = await _free_balance_rao(substrate, signer_ss58)
    except Exception:
        return None
    if free >= deposit:
        return None
    amount = _tao_ceil(deposit + _FEE_ALLOWANCE_RAO - free)
    return (
        f"the opening approval reserves a {_tao(deposit)} multisig deposit the "
        f"signer cannot cover: fund {signer_ss58} with ≥ {amount} — the deposit "
        "is returned when the op executes"
    )


@dataclass
class Multisig:
    """An M-of-N signer set and its derived account address.

    Create one via ``await client.multisig(signatories, threshold)`` so the
    address is derived against the connected runtime. Signatory order does not
    matter — the address is deterministic in the *set* and threshold.
    """

    signatories: list[str]
    threshold: int
    address: str
    _client: "Client"
    _account: Any  # transport MultiAccountId, carries the derived id
    account_mode: str = "legacy"

    async def protection_call(self, *, deposit_payer: str):
        """Build the permanent PQ authority registration/check for this account.

        Approve this call through the multisig quorum before funding. The
        named deposit payer must be the final executing member and consents
        through its authenticated outer signature. Existing groups use the
        same explicit opt-in. This does not alter any pending economic call.
        """
        from .hashed import multisig_protection_call

        if self.account_mode == "safe":
            raise ValueError("safe multisigs do not use permanent authority registration")
        return await multisig_protection_call(
            self._client._substrate, self.signatories, self.threshold, deposit_payer=deposit_payer
        )

    async def protection_status(self) -> dict:
        """Read finalized eligibility and quorum-approved registration."""
        from .hashed import multisig_protection_status

        if self.account_mode == "safe":
            return {"eligible": False, "registered": False, "safe_derivation": True}
        return await multisig_protection_status(
            self._client._substrate, self.signatories, self.threshold
        )

    async def funding_call(self, amount_rao: int):
        """Build funding with an atomic check for every eligible protected group.

        Eligible legacy groups must first approve protection_call() via their
        own quorum and wait for finalization. Safe groups need no registration.
        """
        if isinstance(amount_rao, bool) or not isinstance(amount_rao, int) or amount_rao <= 0:
            raise ValueError("funding amount must be a positive integer number of rao")
        status = await self.protection_status()
        payment = await self._client.compose(
            generated_calls.Balances.transfer_keep_alive(dest=self.address, value=amount_rao)
        )
        if not status["eligible"]:
            return payment
        if not status["registered"]:
            raise ValueError(
                "this multisig must approve protection_call(deposit_payer=...) "
                "through its quorum and finalize it before funding"
            )
        # Registration is already final; this produces check_derived only.
        guard = await self.protection_call(deposit_payer=self.address)
        return await self._client.compose(generated_calls.Utility.batch_all(calls=[guard, payment]))

    async def approve(
        self,
        call,
        wallet: WalletLike,
        *,
        signer: str = "coldkey",
        wait_for_inclusion: bool = True,
        wait_for_finalization: bool = False,
        shielded: bool | None = None,
        expected_timepoint=...,
        expected_spec_version: int | None = None,
    ):
        """Approve ``call`` as one signatory; executes it once the threshold is met.

        ``call`` is a generated builder from ``bittensor.calls`` (composed
        automatically). Returns a typed ``ExtrinsicResult``: the executing
        (threshold-reaching) approval carries the inner call's events, earlier
        approvals just record consent. Every signatory must pass the identical
        call for the on-chain hashes to match.

        ``shielded=True`` encrypts this signer's ``as_multi`` the same way
        :meth:`Executor.submit_shielded` encrypts an intent — the inner call
        hash is unchanged, so later approvals still chain. Account registration
        defaults to Shield when available; ``shielded=False`` opts out.
        """
        public = public_view(wallet, signer)
        warn_legacy_mldsa(self.account_mode, public)
        member = bytes(ss58_decode(public.ss58_address))
        if member not in {bytes(ss58_decode(address)) for address in self.signatories}:
            raise ValueError("the selected signer is not a member of this multisig")
        from .shielding import burned_registration_requires_shield, registration_shield_default

        substrate = self._client._substrate
        composed = await self._client.compose(call)
        if await burned_registration_requires_shield(substrate, composed):
            if shielded is False:
                raise ValueError("burned registration must be submitted MEV-shielded")
            shielded = True
        if shielded is None:
            shielded = await registration_shield_default(substrate, composed)
        guard = {} if expected_timepoint is ... else {"expected_timepoint": expected_timepoint}
        spec_guard = (
            {}
            if expected_spec_version is None
            else {"expected_spec_version": expected_spec_version}
        )
        as_multi = await self._preflight_funds(
            composed,
            wallet,
            signer,
            shielded=bool(shielded),
            **(guard if shielded else {}),
        )
        if shielded and expected_spec_version is not None:
            for reviewed_call in (composed, as_multi):
                if reviewed_call.spec_version != expected_spec_version:
                    raise ValueError(
                        f"Composed runtime specVersion {reviewed_call.spec_version} differs "
                        f"from reviewed {expected_spec_version}; regenerate and review the proposal"
                    )
        keypair = resolve_signer(wallet, signer)
        if not shielded:
            return await self._client._substrate.submit_multisig(
                composed,
                keypair,
                self._account,
                wait_for_inclusion=wait_for_inclusion,
                wait_for_finalization=wait_for_finalization,
                **guard,
                **spec_guard,
            )
        return await self._client._executor._submit_encrypted_call(
            as_multi,
            keypair,
            {},
            period=MEV_SHIELD_ERA_PERIOD,
            wait_for_inclusion=wait_for_inclusion,
            wait_for_finalization=wait_for_finalization,
            **spec_guard,
        )

    async def _compose_as_multi(self, composed, keypair, *, pending=...):
        """Build the same ``Multisig.as_multi`` the clear approve path signs."""
        substrate = self._client._substrate
        call_hash = "0x" + bytes(composed.call_hash).hex()
        if pending is ...:
            pending = await substrate.query(
                *generated_storage.Multisig.Multisigs, [self.address, call_hash]
            )
        maybe_timepoint = pending["when"] if pending else None
        others = [
            address
            for address in self._account.signatories
            if bytes(ss58_decode(address)) != bytes(ss58_decode(keypair.ss58_address))
        ]
        if self.threshold == 1:
            return await self._client.compose(
                multisig_call(
                    "as_multi_threshold_1",
                    account_mode=self.account_mode,
                    other_signatories=others,
                    call=composed,
                )
            )
        max_weight = await substrate.estimate_weight(composed, keypair)
        return await self._client.compose(
            multisig_call(
                "as_multi",
                account_mode=self.account_mode,
                threshold=self.threshold,
                other_signatories=others,
                maybe_timepoint=maybe_timepoint,
                call=composed,
                max_weight=max_weight,
            )
        )

    async def _preflight_funds(
        self, composed, wallet: WalletLike, signer: str, *, shielded=False, expected_timepoint=...
    ):
        """Refuse an approval whose signer cannot pay, before anything signs.

        Whether this approval *opens* the operation (and so reserves the
        deposit) is read from pending state: no entry for this call hash means
        the signer is the opener. The fee is estimated against the same
        ``as_multi`` wrapper the transport will submit. Everything up to the
        comparison is best-effort for plain submissions. Shield reuses this
        exact public-only wrapper after checking its complete fee requirement.
        """
        substrate = self._client._substrate
        try:
            pub = public_view(wallet, signer)
            call_hash = "0x" + bytes(composed.call_hash).hex()
            pending = await substrate.query(
                *generated_storage.Multisig.Multisigs, [self.address, call_hash]
            )
            timepoint = pending["when"] if pending else None
            if expected_timepoint is not ... and (
                self.threshold < 2 or timepoint != expected_timepoint
            ):
                raise ValueError(
                    "Multisig operation no longer matches the requested opening or timepoint; "
                    "refusing to sign"
                )
            outer = await self._compose_as_multi(composed, pub, pending=pending)
        except Exception as error:
            if shielded:
                raise ChainError(
                    f"could not prepare shielded multisig approval: {error}"
                ) from error
            return
        await check_multisig_funds(
            substrate,
            signer_ss58=pub.ss58_address,
            threshold=self.threshold,
            opening=not pending,
            outer_call=outer,
            fee_keypair=pub,
            signer_label=getattr(wallet, "name", None),
            shielded=shielded,
        )
        return outer

    def __repr__(self) -> str:
        return (
            f"Multisig(address={self.address!r}, "
            f"threshold={self.threshold}, signatories={len(self.signatories)})"
        )
