//! Bindings for `bittensor_core::timelock` and `mlkem` — the portable
//! subset. Drand fetching stays in the TS shell: extract the round with
//! `revealRound`, fetch the round's signature over HTTP, then finish with
//! `decryptWithSignature`.

use bittensor_core::timelock::epoch_schedule::{self, EpochScheduleError, EpochScheduleState};
use bittensor_core::{mlkem, timelock};
use js_sys::{Array, BigInt, Object, Reflect, Uint8Array};
use wasm_bindgen::prelude::*;

use crate::errors::{to_js_err, value_err};
use crate::values::{set_own, u64_arg};

fn bytes_round_pair(bytes: &[u8], round: u64) -> Array {
    let out = Array::new();
    out.push(&Uint8Array::from(bytes).into());
    out.push(&JsValue::from_f64(round as f64));
    out
}

/// Timelock-encrypted weights commitment using the stateful epoch model
/// (v2): simulates the chain's block pipeline to find the reveal block, then
/// encrypts to the drand round covering it. Returns `[ciphertext, round]`.
#[allow(clippy::too_many_arguments)]
#[wasm_bindgen(js_name = getEncryptedCommitV2)]
pub fn get_encrypted_commit_v2(
    uids: Vec<u16>,
    weights: Vec<u16>,
    version_key: &JsValue,
    last_epoch_block: &JsValue,
    pending_epoch_at: &JsValue,
    subnet_epoch_index: &JsValue,
    tempo: u16,
    blocks_since_last_step: &JsValue,
    current_block: &JsValue,
    subnet_reveal_period_epochs: &JsValue,
    block_time: f64,
    hotkey: Vec<u8>,
) -> Result<Array, JsValue> {
    let state = EpochScheduleState {
        last_epoch_block: u64_arg(last_epoch_block, "lastEpochBlock")?,
        pending_epoch_at: u64_arg(pending_epoch_at, "pendingEpochAt")?,
        subnet_epoch_index: u64_arg(subnet_epoch_index, "subnetEpochIndex")?,
        tempo,
        blocks_since_last_step: u64_arg(blocks_since_last_step, "blocksSinceLastStep")?,
        current_block: u64_arg(current_block, "currentBlock")?,
    };
    let (ciphertext, round) = timelock::generate_commit_v2(
        uids,
        weights,
        u64_arg(version_key, "versionKey")?,
        state,
        u64_arg(subnet_reveal_period_epochs, "subnetRevealPeriodEpochs")?,
        block_time,
        hotkey,
    )
    .map_err(to_js_err)?;
    Ok(bytes_round_pair(&ciphertext, round))
}

/// Encrypt a string commitment to the round `blocksUntilReveal` blocks from
/// now. Returns `[ciphertext, round]`.
#[wasm_bindgen(js_name = getEncryptedCommitment)]
pub fn get_encrypted_commitment(
    data: &str,
    blocks_until_reveal: &JsValue,
    block_time: Option<f64>,
) -> Result<Array, JsValue> {
    let (ciphertext, round) = timelock::encrypt_commitment(
        data,
        u64_arg(blocks_until_reveal, "blocksUntilReveal")?,
        block_time.unwrap_or(12.0),
    )
    .map_err(to_js_err)?;
    Ok(bytes_round_pair(&ciphertext, round))
}

/// Encrypt binary data to the round `nBlocks` blocks from now, wrapped in
/// the `UserData` envelope carrying the reveal round. Returns
/// `[ciphertext, round]`.
#[wasm_bindgen(js_name = encrypt)]
pub fn encrypt(data: &[u8], n_blocks: &JsValue, block_time: Option<f64>) -> Result<Array, JsValue> {
    let (payload, round) = timelock::encrypt_n_blocks(
        data,
        u64_arg(n_blocks, "nBlocks")?,
        block_time.unwrap_or(12.0),
    )
    .map_err(to_js_err)?;
    Ok(bytes_round_pair(&payload, round))
}

/// Encrypt binary data to a specific drand reveal round, wrapped in the
/// `UserData` envelope. Returns `[ciphertext, round]`.
#[wasm_bindgen(js_name = encryptAtRound)]
pub fn encrypt_at_round(data: &[u8], reveal_round: &JsValue) -> Result<Array, JsValue> {
    let (payload, round) = timelock::encrypt_at_round(data, u64_arg(reveal_round, "revealRound")?)
        .map_err(to_js_err)?;
    Ok(bytes_round_pair(&payload, round))
}

/// The drand reveal round a `UserData` envelope was encrypted to. The shell
/// fetches this round's BLS signature and calls `decryptWithSignature`.
#[wasm_bindgen(js_name = revealRound)]
pub fn reveal_round(encrypted_data: &[u8]) -> Result<f64, JsValue> {
    timelock::reveal_round(encrypted_data)
        .map(|round| round as f64)
        .map_err(to_js_err)
}

/// Inner compressed TLE ciphertext from a `UserData` envelope, for
/// `Commitments.set_commitment` `TimelockEncrypted.encrypted`.
#[wasm_bindgen(js_name = innerCiphertext)]
pub fn inner_ciphertext(encrypted_data: &[u8]) -> Result<Vec<u8>, JsValue> {
    timelock::inner_ciphertext(encrypted_data).map_err(to_js_err)
}

/// Decrypt a `UserData` envelope with an already-fetched signature (hex).
#[wasm_bindgen(js_name = decryptWithSignature)]
pub fn decrypt_with_signature(
    encrypted_data: &[u8],
    signature_hex: &str,
) -> Result<Vec<u8>, JsValue> {
    timelock::decrypt_with_signature(encrypted_data, signature_hex).map_err(to_js_err)
}

/// Encrypt data using ML-KEM-768 + XChaCha20Poly1305. The public key is
/// rotated every block and can be queried from the NextKey storage item.
#[wasm_bindgen(js_name = encryptMlkem768)]
pub fn encrypt_mlkem768(
    pk_bytes: &[u8],
    plaintext: &[u8],
    include_key_hash: Option<bool>,
) -> Result<Vec<u8>, JsValue> {
    mlkem::seal(pk_bytes, plaintext, include_key_hash.unwrap_or(false)).map_err(to_js_err)
}

/// The KDF identifier used by ML-KEM encryption.
#[wasm_bindgen(js_name = mlkemKdfId)]
pub fn mlkem_kdf_id() -> Vec<u8> {
    mlkem::KDF_ID.to_vec()
}

fn state_field(obj: &JsValue, name: &str) -> Result<JsValue, JsValue> {
    Reflect::get(obj, &JsValue::from_str(name))
        .map_err(|_| value_err(format!("epoch state missing {name}")))
}

fn epoch_state_from_js(state: &JsValue) -> Result<EpochScheduleState, JsValue> {
    let tempo_val = u64_arg(&state_field(state, "tempo")?, "tempo")?;
    let tempo = u16::try_from(tempo_val).map_err(|_| value_err("tempo exceeds u16"))?;
    Ok(EpochScheduleState {
        last_epoch_block: u64_arg(&state_field(state, "lastEpochBlock")?, "lastEpochBlock")?,
        pending_epoch_at: u64_arg(&state_field(state, "pendingEpochAt")?, "pendingEpochAt")?,
        subnet_epoch_index: u64_arg(&state_field(state, "subnetEpochIndex")?, "subnetEpochIndex")?,
        tempo,
        blocks_since_last_step: u64_arg(
            &state_field(state, "blocksSinceLastStep")?,
            "blocksSinceLastStep",
        )?,
        current_block: u64_arg(&state_field(state, "currentBlock")?, "currentBlock")?,
    })
}

fn big_u64_js(value: u64) -> Result<JsValue, JsValue> {
    BigInt::new(&JsValue::from_str(&value.to_string()))
        .map(Into::into)
        .map_err(|_| value_err("failed to build BigInt"))
}

fn epoch_state_to_js(state: EpochScheduleState) -> Result<JsValue, JsValue> {
    let out = Object::new();
    set_own(&out, "lastEpochBlock", &big_u64_js(state.last_epoch_block)?)?;
    set_own(&out, "pendingEpochAt", &big_u64_js(state.pending_epoch_at)?)?;
    set_own(
        &out,
        "subnetEpochIndex",
        &big_u64_js(state.subnet_epoch_index)?,
    )?;
    set_own(&out, "tempo", &JsValue::from(state.tempo))?;
    set_own(
        &out,
        "blocksSinceLastStep",
        &big_u64_js(state.blocks_since_last_step)?,
    )?;
    set_own(&out, "currentBlock", &big_u64_js(state.current_block)?)?;
    Ok(out.into())
}

#[wasm_bindgen(js_name = epochShouldRun)]
pub fn should_run_epoch(state: &JsValue, block: &JsValue) -> Result<bool, JsValue> {
    Ok(epoch_schedule::should_run_epoch(
        &epoch_state_from_js(state)?,
        u64_arg(block, "block")?,
    ))
}

#[wasm_bindgen(js_name = epochCurrentPreRunCoinbase)]
pub fn current_epoch_pre_run_coinbase(
    state: &JsValue,
    block: &JsValue,
) -> Result<JsValue, JsValue> {
    big_u64_js(epoch_schedule::current_epoch_with_lookahead(
        &epoch_state_from_js(state)?,
        u64_arg(block, "block")?,
    ))
}

#[wasm_bindgen(js_name = epochCurrentWithLookahead)]
pub fn current_epoch_with_lookahead(state: &JsValue, block: &JsValue) -> Result<JsValue, JsValue> {
    big_u64_js(epoch_schedule::current_epoch_with_lookahead(
        &epoch_state_from_js(state)?,
        u64_arg(block, "block")?,
    ))
}

#[wasm_bindgen(js_name = epochSimulateRunCoinbase)]
pub fn simulate_run_coinbase(state: &JsValue, block: &JsValue) -> Result<JsValue, JsValue> {
    epoch_state_to_js(epoch_schedule::simulate_run_coinbase(
        &epoch_state_from_js(state)?,
        u64_arg(block, "block")?,
    ))
}

#[wasm_bindgen(js_name = epochAdvanceBlocks)]
pub fn advance_blocks(state: &JsValue, start: &JsValue, end: &JsValue) -> Result<JsValue, JsValue> {
    epoch_state_to_js(epoch_schedule::advance_blocks(
        &epoch_state_from_js(state)?,
        u64_arg(start, "start")?,
        u64_arg(end, "end")?,
    ))
}

#[wasm_bindgen(js_name = epochPredictFirstRevealBlock)]
pub fn predict_first_reveal_block(
    state: &JsValue,
    reveal_period_epochs: &JsValue,
) -> Result<JsValue, JsValue> {
    epoch_schedule::predict_first_reveal_block(
        &epoch_state_from_js(state)?,
        u64_arg(reveal_period_epochs, "revealPeriodEpochs")?,
    )
    .map_err(|err| value_err(err.to_string()))
    .and_then(big_u64_js)
}

#[wasm_bindgen(js_name = epochPredictFirstRevealBlockResult)]
pub fn predict_first_reveal_block_result(
    state: &JsValue,
    reveal_period_epochs: &JsValue,
) -> Result<JsValue, JsValue> {
    let out = Object::new();
    match epoch_schedule::predict_first_reveal_block(
        &epoch_state_from_js(state)?,
        u64_arg(reveal_period_epochs, "revealPeriodEpochs")?,
    ) {
        Ok(block) => {
            set_own(&out, "ok", &JsValue::TRUE)?;
            set_own(&out, "block", &big_u64_js(block)?)?;
            set_own(&out, "error", &JsValue::NULL)?;
        }
        Err(error) => {
            let name = match error {
                EpochScheduleError::BoundExceeded => "BoundExceeded",
                EpochScheduleError::TempoIsZero => "TempoIsZero",
            };
            set_own(&out, "ok", &JsValue::FALSE)?;
            set_own(&out, "block", &JsValue::NULL)?;
            set_own(&out, "error", &JsValue::from_str(name))?;
        }
    }
    Ok(out.into())
}
