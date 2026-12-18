//! Scheme-tagged Aura and GRANDPA authority keys returned by the node RPC.
//!
//! This is node keystore tooling, not an account/sudo migration path. Callers
//! must connect only to a trusted validator node over a secure transport.

use crate::{client::Client, error::CoreError};
use codec::{Compact, Decode};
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

fn scheme_id_from_name(scheme: &str) -> Option<u8> {
    match scheme {
        "slh-dsa-shake-128s" => Some(1),
        "ml-dsa-44" => Some(2),
        "ml-dsa-65" => Some(3),
        "ml-dsa-87" => Some(4),
        _ => None,
    }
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
    Compact::<u32>::decode(data)
        .map(|length| length.0 as usize)
        .map_err(|_| CoreError::Rpc("non-canonical compact PQ response length".into()))
}

/// Decode one canonical derived-enum SCALE `PqAuthorityId::Pq { scheme, public }`:
/// `0x01 || scheme(1..=4) || Compact(public_len) || public`.
fn decode_pq_authority(data: &mut &[u8]) -> Result<(u8, Vec<u8>), CoreError> {
    let start = *data;
    let variant = take(data, 1)?[0];
    if variant != 0x01 {
        return Err(CoreError::Rpc(
            "expected PQ authority variant (0x01)".into(),
        ));
    }
    let scheme = take(data, 1)?[0];
    let expected_len =
        public_len(scheme).ok_or_else(|| CoreError::Rpc("invalid PQ authority scheme".into()))?;
    let encoded_len = compact(data)?;
    if encoded_len != expected_len {
        return Err(CoreError::Rpc(
            "PQ authority public key length does not match scheme".into(),
        ));
    }
    let _public = take(data, expected_len)?;
    let consumed = start.len().saturating_sub(data.len());
    Ok((scheme, start[..consumed].to_vec()))
}

fn is_loopback_host(host: &str) -> bool {
    let trimmed = host
        .strip_prefix('[')
        .and_then(|h| h.strip_suffix(']'))
        .unwrap_or(host);
    if trimmed.eq_ignore_ascii_case("localhost") {
        return true;
    }
    trimmed
        .parse::<std::net::IpAddr>()
        .is_ok_and(|ip| ip.is_loopback())
}

fn ensure_secure_suri_endpoint(endpoint: &str) -> Result<(), CoreError> {
    let Some((scheme, rest)) = endpoint.split_once("://") else {
        return Err(CoreError::Rpc(
            "refusing to send a secret URI over an unrecognized endpoint scheme".into(),
        ));
    };
    let scheme_lower = scheme.to_ascii_lowercase();
    if matches!(scheme_lower.as_str(), "https" | "wss") {
        return Ok(());
    }
    if !matches!(scheme_lower.as_str(), "http" | "ws") {
        return Err(CoreError::Rpc(
            "refusing to send a secret URI over an unsupported endpoint scheme".into(),
        ));
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, hp)| hp);
    let host = if let Some(bracketed) = host_port.strip_prefix('[') {
        bracketed.split_once(']').map(|(h, _)| h).unwrap_or("")
    } else {
        host_port.split_once(':').map_or(host_port, |(h, _)| h)
    };
    if is_loopback_host(host) {
        return Ok(());
    }
    Err(CoreError::Rpc(
        "refusing to send a secret URI over an unencrypted non-loopback endpoint; use https://, wss://, or a loopback validator node".into(),
    ))
}

impl PqConsensusKeys {
    pub fn decode(mut data: &[u8]) -> Result<Self, CoreError> {
        let (aura_scheme, aura) = decode_pq_authority(&mut data)?;
        let (grandpa_scheme, grandpa) = decode_pq_authority(&mut data)?;
        if aura_scheme != grandpa_scheme {
            return Err(CoreError::Rpc("Aura and GRANDPA PQ schemes differ".into()));
        }
        let proof_len = signature_len(aura_scheme);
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

    pub fn decode_for_scheme(data: &[u8], scheme: &str) -> Result<Self, CoreError> {
        let expected_scheme = scheme_id_from_name(scheme).ok_or_else(|| {
            CoreError::Rpc(format!(
                "authority type must be one of {}",
                PQ_AUTHORITY_SCHEMES.join(", ")
            ))
        })?;
        let keys = Self::decode(data)?;
        if keys.aura.get(1).copied() != Some(expected_scheme) {
            return Err(CoreError::Rpc(format!(
                "PQ authority RPC returned scheme index {:?}, expected {scheme} ({expected_scheme})",
                keys.aura.get(1)
            )));
        }
        Ok(keys)
    }

    pub fn generate(
        client: &Client,
        scheme: &str,
        suri: Option<&str>,
        account: &str,
    ) -> Result<Self, CoreError> {
        if scheme_id_from_name(scheme).is_none() {
            return Err(CoreError::Rpc(format!(
                "authority type must be one of {}",
                PQ_AUTHORITY_SCHEMES.join(", ")
            )));
        }
        if account.trim().is_empty() {
            return Err(CoreError::Rpc("payout account is required".into()));
        }
        if let Some(secret_uri) = suri {
            if secret_uri.trim().is_empty() {
                return Err(CoreError::Rpc(
                    "secret URI cannot be empty; omit suri to generate random keys".into(),
                ));
            }
            ensure_secure_suri_endpoint(&client.endpoint())?;
        }
        let result = client.rpc_value(
            "author_generatePqConsensusKeys",
            json!([suri, scheme, account]),
        )?;
        let JsonValue::String(hex) = result else {
            return Err(CoreError::Rpc(
                "PQ authority RPC returned a non-string".into(),
            ));
        };
        let data = hex::decode(hex.strip_prefix("0x").unwrap_or(&hex))
            .map_err(|error| CoreError::Rpc(format!("invalid PQ authority hex: {error}")))?;
        Self::decode_for_scheme(&data, scheme)
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;
    use codec::Encode;

    fn encode_response(scheme: u8, aura_fill: u8, grandpa_fill: u8) -> Vec<u8> {
        let pub_len = public_len(scheme).unwrap();
        let sig_len = signature_len(scheme);
        let mut encoded = Vec::new();
        for fill in [aura_fill, grandpa_fill] {
            encoded.push(0x01);
            encoded.push(scheme);
            Compact(pub_len as u32).encode_to(&mut encoded);
            encoded.extend(std::iter::repeat_n(fill, pub_len));
        }
        Compact(sig_len as u32).encode_to(&mut encoded);
        encoded.extend(std::iter::repeat_n(3u8, sig_len));
        Compact(sig_len as u32).encode_to(&mut encoded);
        encoded.extend(std::iter::repeat_n(4u8, sig_len));
        encoded
    }

    #[test]
    fn decodes_all_four_schemes_and_exact_proofs() -> Result<(), CoreError> {
        for (name, scheme, pub_len, sig_len) in [
            ("slh-dsa-shake-128s", 1u8, 32usize, 7_856usize),
            ("ml-dsa-44", 2u8, 1_312usize, 2_420usize),
            ("ml-dsa-65", 3u8, 1_952usize, 3_309usize),
            ("ml-dsa-87", 4u8, 2_592usize, 4_627usize),
        ] {
            let encoded = encode_response(scheme, 1, 2);
            let keys = PqConsensusKeys::decode_for_scheme(&encoded, name)?;
            let expected_compact_len = Compact(pub_len as u32).encode().len();
            assert_eq!(keys.aura.len(), 2 + expected_compact_len + pub_len);
            assert_eq!(keys.aura[0], 0x01);
            assert_eq!(keys.aura[1], scheme);
            assert_eq!(keys.grandpa_proof_of_possession, vec![4; sig_len]);
        }
        Ok(())
    }

    #[test]
    fn rejects_mismatched_scheme_response() {
        let slh_response = encode_response(1, 1, 2);
        assert!(PqConsensusKeys::decode_for_scheme(&slh_response, "slh-dsa-shake-128s").is_ok());
        assert!(PqConsensusKeys::decode_for_scheme(&slh_response, "ml-dsa-87").is_err());
        assert!(PqConsensusKeys::decode_for_scheme(&slh_response, "ml-dsa-44").is_err());
        assert!(PqConsensusKeys::decode_for_scheme(&slh_response, "unknown").is_err());
    }

    #[test]
    fn rejects_unknown_scheme_legacy_variant_and_trailing_data() {
        assert!(PqConsensusKeys::decode(&[0x00; 33]).is_err());
        assert!(PqConsensusKeys::decode(&[0x82; 1_313]).is_err());
        assert!(PqConsensusKeys::decode(&[0x01, 0x05, 0x00]).is_err());
        let mut valid = encode_response(1, 0, 0);
        valid.push(0);
        assert!(PqConsensusKeys::decode(&valid).is_err());
    }

    #[test]
    fn secret_uri_endpoint_policy_requires_tls_or_loopback() {
        for allowed in [
            "https://validator.example:443",
            "wss://validator.example:9944",
            "http://127.0.0.1:9944",
            "http://127.0.0.2:9944/rpc",
            "http://localhost:9944",
            "http://[::1]:9944",
            "ws://127.0.0.1:9944",
            "ws://[::1]:9944",
        ] {
            assert!(
                ensure_secure_suri_endpoint(allowed).is_ok(),
                "expected secure/loopback endpoint to pass: {allowed}"
            );
        }
        for rejected in [
            "http://validator.example:9944",
            "ws://validator.example:9944",
            "http://10.0.0.5:9944",
            "http://192.168.1.20:9944",
            "http://localhost.evil.example:9944",
            "http://user@10.0.0.5:9944",
            "http://[2001:db8::1]:9944",
            "ftp://127.0.0.1:9944",
            "127.0.0.1:9944",
        ] {
            assert!(
                ensure_secure_suri_endpoint(rejected).is_err(),
                "expected plaintext remote or invalid endpoint to be rejected: {rejected}"
            );
        }
    }
}
