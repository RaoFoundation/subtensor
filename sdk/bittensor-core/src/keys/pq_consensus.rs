//! Scheme-tagged Aura and GRANDPA authority keys returned by the node RPC.
//!
//! This is node keystore tooling, not an account/sudo migration path. Callers
//! must connect only to a trusted validator node over a secure transport.

use crate::{client::Client, error::CoreError};
use serde_json::{json, Value as JsonValue};

pub const PQ_AUTHORITY_SCHEMES: [&str; 4] =
    ["ml-dsa-44", "ml-dsa-65", "ml-dsa-87", "slh-dsa-shake-128s"];

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct PqConsensusKeys {
    pub aura: Vec<u8>,
    pub grandpa: Vec<u8>,
    pub aura_proof_of_possession: Vec<u8>,
    pub grandpa_proof_of_possession: Vec<u8>,
}

fn public_len(scheme: u8) -> Option<usize> {
    match scheme {
        1 => Some(32),
        2 => Some(1_312),
        3 => Some(1_952),
        4 => Some(2_592),
        _ => None,
    }
}

fn signature_len(scheme: u8) -> usize {
    match scheme {
        1 => 7_856,
        2 => 2_420,
        3 => 3_309,
        4 => 4_627,
        _ => unreachable!(),
    }
}

fn take<'a>(data: &mut &'a [u8], length: usize) -> Result<&'a [u8], CoreError> {
    if data.len() < length {
        return Err(CoreError::Rpc("truncated PQ consensus-key response".into()));
    }
    let (head, tail) = data.split_at(length);
    *data = tail;
    Ok(head)
}

fn compact(data: &mut &[u8]) -> Result<usize, CoreError> {
    let first = take(data, 1)?[0];
    match first & 3 {
        0 => Ok((first >> 2) as usize),
        1 => {
            let second = take(data, 1)?[0];
            Ok(u16::from_le_bytes([first, second]) as usize >> 2)
        }
        2 => {
            let rest = take(data, 3)?;
            Ok(u32::from_le_bytes([first, rest[0], rest[1], rest[2]]) as usize >> 2)
        }
        _ => Err(CoreError::Rpc(
            "non-canonical compact PQ response length".into(),
        )),
    }
}

impl PqConsensusKeys {
    pub fn decode(mut data: &[u8]) -> Result<Self, CoreError> {
        let aura_scheme = take(&mut data, 1)?[0];
        let aura_len = aura_scheme
            .checked_sub(0x80)
            .and_then(public_len)
            .ok_or_else(|| CoreError::Rpc("invalid Aura PQ scheme".into()))?;
        let aura = take(&mut data, aura_len)?.to_vec();
        let grandpa_scheme = take(&mut data, 1)?[0];
        let grandpa_len = grandpa_scheme
            .checked_sub(0x80)
            .and_then(public_len)
            .ok_or_else(|| CoreError::Rpc("invalid GRANDPA PQ scheme".into()))?;
        let grandpa = take(&mut data, grandpa_len)?.to_vec();
        let aura = [&[aura_scheme], aura.as_slice()].concat();
        let grandpa = [&[grandpa_scheme], grandpa.as_slice()].concat();
        if aura[0] != grandpa[0] {
            return Err(CoreError::Rpc("Aura and GRANDPA PQ schemes differ".into()));
        }
        let proof_len = signature_len(aura[0] - 0x80);
        let aura_proof_len = compact(&mut data)?;
        let aura_proof_of_possession = take(&mut data, aura_proof_len)?.to_vec();
        let grandpa_proof_len = compact(&mut data)?;
        let grandpa_proof_of_possession = take(&mut data, grandpa_proof_len)?.to_vec();
        if aura_proof_of_possession.len() != proof_len
            || grandpa_proof_of_possession.len() != proof_len
            || !data.is_empty()
        {
            return Err(CoreError::Rpc(
                "malformed PQ proof-of-possession response".into(),
            ));
        }
        Ok(Self {
            aura,
            grandpa,
            aura_proof_of_possession,
            grandpa_proof_of_possession,
        })
    }

    pub fn generate(client: &Client, scheme: &str, suri: Option<&str>) -> Result<Self, CoreError> {
        if !PQ_AUTHORITY_SCHEMES.contains(&scheme) {
            return Err(CoreError::Rpc(format!(
                "authority type must be one of {}",
                PQ_AUTHORITY_SCHEMES.join(", ")
            )));
        }
        let result = client.rpc_value("author_generatePqConsensusKeys", json!([suri, scheme]))?;
        let JsonValue::String(hex) = result else {
            return Err(CoreError::Rpc(
                "PQ authority RPC returned a non-string".into(),
            ));
        };
        let data = hex::decode(hex.strip_prefix("0x").unwrap_or(&hex))
            .map_err(|error| CoreError::Rpc(format!("invalid PQ authority hex: {error}")))?;
        Self::decode(&data)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn decodes_ml44_keys_and_exact_proofs() -> Result<(), CoreError> {
        let mut encoded = vec![0x82];
        encoded.extend([1; 1_312]);
        encoded.push(0x82);
        encoded.extend([2; 1_312]);
        encoded.extend(((2_420u16 << 2) | 1).to_le_bytes());
        encoded.extend([3; 2_420]);
        encoded.extend(((2_420u16 << 2) | 1).to_le_bytes());
        encoded.extend([4; 2_420]);
        let keys = PqConsensusKeys::decode(&encoded)?;
        assert_eq!(keys.aura.len(), 1_313);
        assert_eq!(keys.grandpa_proof_of_possession, vec![4; 2_420]);
        Ok(())
    }

    #[test]
    fn rejects_unknown_scheme_and_trailing_data() {
        assert!(PqConsensusKeys::decode(&[0x80]).is_err());
        let mut valid = vec![0x81];
        valid.extend([0; 32]);
        valid.extend([0x81]);
        valid.extend([0; 32]);
        valid.extend(((7_856u16 << 2) | 1).to_le_bytes());
        valid.extend([0; 7_856]);
        valid.extend(((7_856u16 << 2) | 1).to_le_bytes());
        valid.extend([0; 7_856]);
        valid.push(0);
        assert!(PqConsensusKeys::decode(&valid).is_err());
    }
}
