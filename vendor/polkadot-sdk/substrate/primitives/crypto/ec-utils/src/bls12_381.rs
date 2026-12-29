// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: Apache-2.0

// Licensed under the Apache License, Version 2.0 (the "License");
// you may not use this file except in compliance with the License.
// You may obtain a copy of the License at
//
// 	http://www.apache.org/licenses/LICENSE-2.0
//
// Unless required by applicable law or agreed to in writing, software
// distributed under the License is distributed on an "AS IS" BASIS,
// WITHOUT WARRANTIES OR CONDITIONS OF ANY KIND, either express or implied.
// See the License for the specific language governing permissions and
// limitations under the License.

//! *BLS12-381* types and host functions.

use crate::utils::{self, FAIL_MSG};
use alloc::vec::Vec;
use ark_bls12_381_ext::CurveHooks;
use ark_ec::{
	pairing::{MillerLoopOutput, Pairing},
	short_weierstrass::{Affine as SWAffine, Projective as SWProjective, SWCurveConfig},
	VariableBaseMSM,
};
use ark_scale::{
	hazmat::ArkScaleProjective,
	scale::{Decode, Encode},
};
use sp_runtime_interface::{
	pass_by::{AllocateAndReturnByCodec, PassFatPointerAndRead},
	runtime_interface,
};

/// Configuration for *BLS12-381* curve.
pub type Config = ark_bls12_381_ext::Config<HostHooks>;

/// *BLS12-381* pairing friendly curve.
pub type Bls12_381 = ark_bls12_381_ext::Bls12_381<HostHooks>;

/// G1 group configuration.
pub type G1Config = ark_bls12_381_ext::g1::Config<HostHooks>;
/// An element in G1 (affine).
pub type G1Affine = ark_bls12_381_ext::g1::G1Affine<HostHooks>;
/// An element in G1 (projective).
pub type G1Projective = ark_bls12_381_ext::g1::G1Projective<HostHooks>;

/// G2 group configuration.
pub type G2Config = ark_bls12_381_ext::g2::Config<HostHooks>;
/// An element in G2 (affine).
pub type G2Affine = ark_bls12_381_ext::g2::G2Affine<HostHooks>;
/// An element in G2 (projective).
pub type G2Projective = ark_bls12_381_ext::g2::G2Projective<HostHooks>;

/// G1 and G2 scalar field (Fr).
pub type ScalarField = <Bls12_381 as Pairing>::ScalarField;

/// An element in G1 preprocessed for pairing.
pub type G1Prepared = <Bls12_381 as Pairing>::G1Prepared;
/// An element in G2 preprocessed for pairing.
pub type G2Prepared = <Bls12_381 as Pairing>::G2Prepared;
/// Pairing target field.
pub type TargetField = <Bls12_381 as Pairing>::TargetField;

/// Curve hooks jumping into [`host_calls`] host functions.
#[derive(Copy, Clone)]
pub struct HostHooks;

#[inline(always)]
fn encode_proj_sw<T: SWCurveConfig>(val: &SWProjective<T>) -> Vec<u8> {
	ArkScaleProjective::from(val).encode()
}

#[inline(always)]
fn decode_proj_sw<T: SWCurveConfig>(buf: &[u8]) -> Result<SWProjective<T>, ()> {
	ArkScaleProjective::decode(&mut &buf[..]).map_err(|_| ()).map(|v| v.0)
}

impl CurveHooks for HostHooks {
	fn multi_miller_loop(
		g1: impl Iterator<Item = G1Prepared>,
		g2: impl Iterator<Item = G2Prepared>,
	) -> TargetField {
		let res = host_calls::bls12_381_multi_miller_loop(
			utils::encode_iter(g1),
			utils::encode_iter(g2),
		)
		.expect(FAIL_MSG);
		utils::decode::<TargetField>(&res).expect(FAIL_MSG)
	}

	fn final_exponentiation(target: TargetField) -> TargetField {
		let res =
			host_calls::bls12_381_final_exponentiation(utils::encode(target)).expect(FAIL_MSG);
		utils::decode::<TargetField>(&res).expect(FAIL_MSG)
	}

	fn msm_g1(bases: &[G1Affine], scalars: &[ScalarField]) -> G1Projective {
		let res = host_calls::bls12_381_msm_g1(utils::encode(bases), utils::encode(scalars))
			.expect(FAIL_MSG);
		decode_proj_sw(&res).expect(FAIL_MSG)
	}

	fn msm_g2(bases: &[G2Affine], scalars: &[ScalarField]) -> G2Projective {
		let res = host_calls::bls12_381_msm_g2(utils::encode(bases), utils::encode(scalars))
			.expect(FAIL_MSG);
		decode_proj_sw(&res).expect(FAIL_MSG)
	}

	fn mul_projective_g1(base: &G1Projective, scalar: &[u64]) -> G1Projective {
		let res = host_calls::bls12_381_mul_projective_g1(
			encode_proj_sw(base),
			utils::encode(scalar),
		)
		.expect(FAIL_MSG);
		decode_proj_sw(&res).expect(FAIL_MSG)
	}

	fn mul_projective_g2(base: &G2Projective, scalar: &[u64]) -> G2Projective {
		let res = host_calls::bls12_381_mul_projective_g2(
			encode_proj_sw(base),
			utils::encode(scalar),
		)
		.expect(FAIL_MSG);
		decode_proj_sw(&res).expect(FAIL_MSG)
	}
}

/// Interfaces for working with *Arkworks* *BLS12-381* elliptic curve related types
/// from within the runtime.
///
/// Preserves the `polkadot-stable2506-2` `version_1` host-function ABI so the upgraded
/// runtime WASM remains 100% compatible with deployed `origin/main` nodes (zero node-upgrade
/// requirement) and new nodes can still execute historical blocks.
///
/// All types are (de-)serialized through the wrapper types from `ark-scale`,
/// with `ark_scale::{ArkScale, ArkScaleProjective}`.
///
/// `ArkScale`'s `Usage` generic parameter is expected to be set to "not-validated"
/// and "not-compressed".
#[runtime_interface]
pub trait HostCalls {
	/// Pairing multi Miller loop for *BLS12-381*.
	///
	/// - Receives encoded:
	///   - `a`: `ArkScale<Vec<G1Affine>>`.
	///   - `b`: `ArkScale<Vec<G2Affine>>`.
	/// - Returns encoded: `ArkScale<Bls12_381::TargetField>`.
	fn bls12_381_multi_miller_loop(
		a: PassFatPointerAndRead<Vec<u8>>,
		b: PassFatPointerAndRead<Vec<u8>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, ()>> {
		let g1 = utils::decode::<Vec<ark_bls12_381::G1Affine>>(&a).map_err(|_| ())?;
		let g2 = utils::decode::<Vec<ark_bls12_381::G2Affine>>(&b).map_err(|_| ())?;
		let res = ark_bls12_381::Bls12_381::multi_miller_loop(g1, g2);
		Ok(utils::encode(res.0))
	}

	/// Pairing final exponentiation for *BLS12-381*.
	///
	/// - Receives encoded: `ArkScale<Bls12_381::TargetField>`.
	/// - Returns encoded: `ArkScale<Bls12_381::TargetField>`.
	fn bls12_381_final_exponentiation(
		f: PassFatPointerAndRead<Vec<u8>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, ()>> {
		let target =
			utils::decode::<<ark_bls12_381::Bls12_381 as Pairing>::TargetField>(&f)
				.map_err(|_| ())?;
		let res = ark_bls12_381::Bls12_381::final_exponentiation(MillerLoopOutput(target))
			.ok_or(())?;
		Ok(utils::encode(res.0))
	}

	/// Multi scalar multiplication on *G1* for *BLS12-381*.
	///
	/// - Receives encoded:
	///   - `bases`: `ArkScale<Vec<G1Affine>>`.
	///   - `scalars`: `ArkScale<Vec<G1Config::ScalarField>>`.
	/// - Returns encoded: `ArkScaleProjective<ark_bls12_381::G1Projective>`.
	fn bls12_381_msm_g1(
		bases: PassFatPointerAndRead<Vec<u8>>,
		scalars: PassFatPointerAndRead<Vec<u8>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, ()>> {
		let bases =
			utils::decode::<Vec<SWAffine<ark_bls12_381::g1::Config>>>(&bases).map_err(|_| ())?;
		let scalars =
			utils::decode::<Vec<ark_bls12_381::Fr>>(&scalars).map_err(|_| ())?;
		let res = <SWProjective<ark_bls12_381::g1::Config> as VariableBaseMSM>::msm(
			&bases, &scalars,
		)
		.map_err(|_| ())?;
		Ok(encode_proj_sw(&res))
	}

	/// Multi scalar multiplication on *G2* for *BLS12-381*.
	///
	/// - Receives encoded:
	///   - `bases`: `ArkScale<Vec<G2Affine>>`.
	///   - `scalars`: `ArkScale<Vec<G2Config::ScalarField>>`.
	/// - Returns encoded: `ArkScaleProjective<ark_bls12_381::G2Projective>`.
	fn bls12_381_msm_g2(
		bases: PassFatPointerAndRead<Vec<u8>>,
		scalars: PassFatPointerAndRead<Vec<u8>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, ()>> {
		let bases =
			utils::decode::<Vec<SWAffine<ark_bls12_381::g2::Config>>>(&bases).map_err(|_| ())?;
		let scalars =
			utils::decode::<Vec<ark_bls12_381::Fr>>(&scalars).map_err(|_| ())?;
		let res = <SWProjective<ark_bls12_381::g2::Config> as VariableBaseMSM>::msm(
			&bases, &scalars,
		)
		.map_err(|_| ())?;
		Ok(encode_proj_sw(&res))
	}

	/// Projective multiplication on *G1* for *BLS12-381*.
	///
	/// - Receives encoded:
	///   - `base`: `ArkScaleProjective<G1Projective>`.
	///   - `scalar`: `ArkScale<Vec<u64>>`.
	/// - Returns encoded: `ArkScaleProjective<G1Projective>`.
	fn bls12_381_mul_projective_g1(
		base: PassFatPointerAndRead<Vec<u8>>,
		scalar: PassFatPointerAndRead<Vec<u8>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, ()>> {
		let base = decode_proj_sw::<ark_bls12_381::g1::Config>(&base)?;
		let scalar = utils::decode::<Vec<u64>>(&scalar).map_err(|_| ())?;
		let res = <ark_bls12_381::g1::Config as SWCurveConfig>::mul_projective(&base, &scalar);
		Ok(encode_proj_sw(&res))
	}

	/// Projective multiplication on *G2* for *BLS12-381*.
	///
	/// - Receives encoded:
	///   - `base`: `ArkScaleProjective<G2Projective>`.
	///   - `scalar`: `ArkScale<Vec<u64>>`.
	/// - Returns encoded: `ArkScaleProjective<G2Projective>`.
	fn bls12_381_mul_projective_g2(
		base: PassFatPointerAndRead<Vec<u8>>,
		scalar: PassFatPointerAndRead<Vec<u8>>,
	) -> AllocateAndReturnByCodec<Result<Vec<u8>, ()>> {
		let base = decode_proj_sw::<ark_bls12_381::g2::Config>(&base)?;
		let scalar = utils::decode::<Vec<u64>>(&scalar).map_err(|_| ())?;
		let res = <ark_bls12_381::g2::Config as SWCurveConfig>::mul_projective(&base, &scalar);
		Ok(encode_proj_sw(&res))
	}
}

#[cfg(test)]
mod tests {
	use super::*;
	use crate::utils::testing::*;

	#[test]
	fn mul_g1_works() {
		mul_test::<G1Affine, ark_bls12_381::G1Affine>();
	}

	#[test]
	fn msm_g1_works() {
		msm_test::<G1Affine, ark_bls12_381::G1Affine>();
	}

	#[test]
	fn mul_g2_works() {
		mul_test::<G2Affine, ark_bls12_381::G2Affine>();
	}

	#[test]
	fn msm_g2_works() {
		msm_test::<G2Affine, ark_bls12_381::G2Affine>();
	}

	#[test]
	fn pairing_works() {
		pairing_test::<Bls12_381, ark_bls12_381::Bls12_381>();
	}
}
