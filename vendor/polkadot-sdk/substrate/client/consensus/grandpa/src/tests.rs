// This file is part of Substrate.

// Copyright (C) Parity Technologies (UK) Ltd.
// SPDX-License-Identifier: GPL-3.0-or-later WITH Classpath-exception-2.0

// This program is free software: you can redistribute it and/or modify
// it under the terms of the GNU General Public License as published by
// the Free Software Foundation, either version 3 of the License, or
// (at your option) any later version.

// This program is distributed in the hope that it will be useful,
// but WITHOUT ANY WARRANTY; without even the implied warranty of
// MERCHANTABILITY or FITNESS FOR A PARTICULAR PURPOSE. See the
// GNU General Public License for more details.

// You should have received a copy of the GNU General Public License
// along with this program. If not, see <https://www.gnu.org/licenses/>.

//! Tests and test helpers for GRANDPA.

use super::*;
use assert_matches::assert_matches;
use async_trait::async_trait;
use environment::HasVoted;
use futures_timer::Delay;
use parking_lot::{Mutex, RwLock};
use sc_client_api::StorageProvider;
use sc_consensus::{
	BlockImport, BlockImportParams, BoxJustificationImport, ForkChoiceStrategy, ImportResult,
	ImportedAux, StateAction, StorageChanges,
};
use sc_network::config::Role;
use sc_network_test::{
	Block, BlockImportAdapter, FullPeerConfig, Hash, PassThroughVerifier, Peer, PeersClient,
	PeersFullClient, TestClient, TestNetFactory,
};
use sc_transaction_pool_api::RejectAllTxPool;
use sp_api::{ApiRef, ProvideRuntimeApi};
use sp_consensus::{BlockOrigin, Error as ConsensusError, SelectChain};
use sp_consensus_grandpa::{
	AuthorityList, EquivocationProof, GrandpaApi, OpaqueKeyOwnershipProof, GRANDPA_ENGINE_ID,
};
use sp_core::H256;
use sp_keyring::Ed25519Keyring;
use sp_keystore::{testing::MemoryKeystore, Keystore, KeystorePtr};
use sp_runtime::{
	codec::Encode,
	generic::{BlockId, DigestItem},
	traits::{Block as BlockT, Header as HeaderT},
	Justifications,
};
use std::{collections::HashSet, pin::Pin};
use substrate_test_runtime_client::{runtime::BlockNumber, BlockBuilderExt};
use tokio::runtime::Handle;

use authorities::AuthoritySet;
use communication::grandpa_protocol_name;
use sc_block_builder::{BlockBuilder, BlockBuilderBuilder};
use sc_consensus::LongestChain;
use sp_application_crypto::key_types::GRANDPA;

type TestLinkHalf =
	LinkHalf<Block, PeersFullClient, LongestChain<substrate_test_runtime_client::Backend, Block>>;
type PeerData = Mutex<Option<TestLinkHalf>>;
type GrandpaPeer = Peer<PeerData, GrandpaBlockImport>;
type GrandpaBlockImport = crate::GrandpaBlockImport<
	substrate_test_runtime_client::Backend,
	Block,
	PeersFullClient,
	LongestChain<substrate_test_runtime_client::Backend, Block>,
>;

const JUSTIFICATION_IMPORT_PERIOD: u32 = 32;

#[derive(Default)]
struct GrandpaTestNet {
	peers: Vec<GrandpaPeer>,
	test_config: TestApi,
}

impl GrandpaTestNet {
	fn new(test_config: TestApi, n_authority: usize, n_full: usize) -> Self {
		let mut net =
			GrandpaTestNet { peers: Vec::with_capacity(n_authority + n_full), test_config };

		for _ in 0..n_authority {
			net.add_authority_peer();
		}

		for _ in 0..n_full {
			net.add_full_peer();
		}

		net
	}
}

impl GrandpaTestNet {
	fn add_authority_peer(&mut self) {
		self.add_full_peer_with_config(FullPeerConfig {
			notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
			is_authority: true,
			..Default::default()
		})
	}
}

impl TestNetFactory for GrandpaTestNet {
	type Verifier = PassThroughVerifier;
	type PeerData = PeerData;
	type BlockImport = GrandpaBlockImport;

	fn add_full_peer(&mut self) {
		self.add_full_peer_with_config(FullPeerConfig {
			notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
			is_authority: false,
			..Default::default()
		})
	}

	fn make_verifier(&self, _client: PeersClient, _: &PeerData) -> Self::Verifier {
		PassThroughVerifier::new(false) // use non-instant finality.
	}

	fn make_block_import(
		&self,
		client: PeersClient,
	) -> (BlockImportAdapter<Self::BlockImport>, Option<BoxJustificationImport<Block>>, PeerData)
	{
		let (client, backend) = (client.as_client(), client.as_backend());
		let (import, link) = block_import(
			client.clone(),
			JUSTIFICATION_IMPORT_PERIOD,
			&self.test_config,
			LongestChain::new(backend.clone()),
			None,
			None,
		)
		.expect("Could not create block import for fresh peer.");
		let justification_import = Box::new(import.clone());
		(BlockImportAdapter::new(import), Some(justification_import), Mutex::new(Some(link)))
	}

	fn peer(&mut self, i: usize) -> &mut GrandpaPeer {
		&mut self.peers[i]
	}

	fn peers(&self) -> &Vec<GrandpaPeer> {
		&self.peers
	}

	fn peers_mut(&mut self) -> &mut Vec<GrandpaPeer> {
		&mut self.peers
	}

	fn mut_peers<F: FnOnce(&mut Vec<GrandpaPeer>)>(&mut self, closure: F) {
		closure(&mut self.peers);
	}
}

#[derive(Default, Clone)]
pub(crate) struct TestApi {
	genesis_authorities: AuthorityList,
	pq_grandpa_from_set_id: Option<SetId>,
	fail_pq_grandpa_authorities: bool,
}

impl TestApi {
	pub fn new(genesis_authorities: AuthorityList) -> Self {
		TestApi {
			genesis_authorities,
			pq_grandpa_from_set_id: None,
			fail_pq_grandpa_authorities: false,
		}
	}

	pub fn with_pq_grandpa_from_set_id(mut self, set_id: Option<SetId>) -> Self {
		self.pq_grandpa_from_set_id = set_id;
		self
	}

	pub fn with_pruned_pq_grandpa_state(mut self) -> Self {
		self.fail_pq_grandpa_authorities = true;
		self
	}
}

pub(crate) struct RuntimeApi {
	inner: TestApi,
}

impl ProvideRuntimeApi<Block> for TestApi {
	type Api = RuntimeApi;

	fn runtime_api(&self) -> ApiRef<'_, Self::Api> {
		RuntimeApi { inner: self.clone() }.into()
	}
}

sp_api::mock_impl_runtime_apis! {
	impl GrandpaApi<Block> for RuntimeApi {
		fn grandpa_authorities(&self) -> sp_consensus_grandpa::LegacyAuthorityList {
			sp_consensus_grandpa::legacy_authority_list(&self.inner.genesis_authorities)
		}

		fn current_set_id(&self) -> SetId {
			0
		}

		fn submit_report_equivocation_unsigned_extrinsic(
			_equivocation_proof: EquivocationProof<Hash, BlockNumber>,
			_key_owner_proof: OpaqueKeyOwnershipProof,
		) -> Option<()> {
			None
		}

		fn generate_key_ownership_proof(
			_set_id: SetId,
			_authority_id: AuthorityId,
		) -> Option<OpaqueKeyOwnershipProof> {
			None
		}
	}

	impl sp_consensus_grandpa::PqGrandpaConsensusApi<Block> for RuntimeApi {
		fn pq_aura_from_slot() -> Option<u64> {
			None
		}

		fn pq_grandpa_from_set_id(&self) -> Option<SetId> {
			self.inner.pq_grandpa_from_set_id
		}

		#[advanced]
		fn pq_grandpa_authorities(
			&self,
			_at: <Block as BlockT>::Hash,
		) -> Result<AuthorityList, sp_api::ApiError> {
			if self.inner.fail_pq_grandpa_authorities {
				return Err(sp_api::ApiError::UnknownBlock("pruned historical state".into()))
			}
			Ok(self.inner.genesis_authorities.clone())
		}
	}
}

impl GenesisAuthoritySetProvider<Block> for TestApi {
	fn get(&self) -> sp_blockchain::Result<AuthorityList> {
		Ok(self.genesis_authorities.clone())
	}
}

/// A mock `SelectChain` that allows the user to set the return values for each
/// method. After the `SelectChain` methods are called the pending value is
/// discarded and another call to set new values must be performed.
#[derive(Clone, Default)]
struct MockSelectChain {
	leaves: Arc<Mutex<Option<Vec<Hash>>>>,
	best_chain: Arc<Mutex<Option<<Block as BlockT>::Header>>>,
	finality_target: Arc<Mutex<Option<Hash>>>,
}

impl MockSelectChain {
	fn set_best_chain(&self, best: <Block as BlockT>::Header) {
		*self.best_chain.lock() = Some(best);
	}

	fn set_finality_target(&self, target: Hash) {
		*self.finality_target.lock() = Some(target);
	}
}

#[async_trait]
impl SelectChain<Block> for MockSelectChain {
	async fn leaves(&self) -> Result<Vec<Hash>, ConsensusError> {
		Ok(self.leaves.lock().take().unwrap())
	}

	async fn best_chain(&self) -> Result<<Block as BlockT>::Header, ConsensusError> {
		Ok(self.best_chain.lock().take().unwrap())
	}

	async fn finality_target(
		&self,
		_base_hash: Hash,
		_maybe_max_number: Option<NumberFor<Block>>,
	) -> Result<Hash, ConsensusError> {
		Ok(self.finality_target.lock().take().unwrap())
	}
}

// A mock voting rule that allows asserting an expected value for best block
#[derive(Clone, Default)]
struct AssertBestBlock(Arc<Mutex<Option<Hash>>>);

impl<B> VotingRule<Block, B> for AssertBestBlock
where
	B: HeaderBackend<Block>,
{
	fn restrict_vote(
		&self,
		_backend: Arc<B>,
		_base: &<Block as BlockT>::Header,
		best_target: &<Block as BlockT>::Header,
		_current_target: &<Block as BlockT>::Header,
	) -> VotingRuleResult<Block> {
		if let Some(expected) = *self.0.lock() {
			assert_eq!(best_target.hash(), expected);
		}

		Box::pin(std::future::ready(None))
	}
}

impl AssertBestBlock {
	fn set_expected_best_block(&self, hash: Hash) {
		*self.0.lock() = Some(hash);
	}
}

const TEST_GOSSIP_DURATION: Duration = Duration::from_millis(500);

fn make_ids(keys: &[Ed25519Keyring]) -> AuthorityList {
	keys.iter().map(|&key| key.public().into()).map(|id| (id, 1)).collect()
}

fn create_keystore(authority: Ed25519Keyring) -> KeystorePtr {
	let keystore = MemoryKeystore::new();
	keystore
		.ed25519_generate_new(GRANDPA, Some(&authority.to_seed()))
		.expect("Creates authority key");
	keystore.into()
}

async fn run_until_complete(future: impl Future + Unpin, net: &Arc<Mutex<GrandpaTestNet>>) {
	let drive_to_completion = futures::future::poll_fn(|cx| {
		net.lock().poll(cx);
		Poll::<()>::Pending
	});
	future::select(future, drive_to_completion).await;
}

// Spawns grandpa voters. Returns a future to spawn on the runtime.
fn initialize_grandpa(
	net: &mut GrandpaTestNet,
	peers: &[Ed25519Keyring],
) -> impl Future<Output = ()> {
	let voters = stream::FuturesUnordered::new();

	for (peer_id, key) in peers.iter().enumerate() {
		let keystore = create_keystore(*key);

		let (net_service, link) = {
			// temporary needed for some reason
			let link =
				net.peers[peer_id].data.lock().take().expect("link initialized at startup; qed");
			(net.peers[peer_id].network_service().clone(), link)
		};
		let sync = net.peers[peer_id].sync_service().clone();
		let notification_service = net.peers[peer_id]
			.take_notification_service(&grandpa_protocol_name::NAME.into())
			.unwrap();

		let grandpa_params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 32,
				keystore: Some(keystore),
				name: Some(format!("peer#{}", peer_id)),
				local_role: Role::Authority,
				observer_enabled: true,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
			telemetry: None,
		};
		let voter =
			run_grandpa_voter(grandpa_params).expect("all in order with client and network");

		fn assert_send<T: Send>(_: &T) {}
		assert_send(&voter);

		voters.push(voter);
	}

	voters.for_each(|_| async move {})
}

// run the voters to completion. provide a closure to be invoked after
// the voters are spawned but before blocking on them.
async fn run_to_completion_with<F>(
	blocks: u64,
	net: Arc<Mutex<GrandpaTestNet>>,
	peers: &[Ed25519Keyring],
	with: F,
) -> u64
where
	F: FnOnce(Handle) -> Option<Pin<Box<dyn Future<Output = ()>>>>,
{
	let mut wait_for = Vec::new();

	let highest_finalized = Arc::new(RwLock::new(0));

	if let Some(f) = (with)(Handle::current()) {
		wait_for.push(f);
	};

	for (peer_id, _) in peers.iter().enumerate() {
		let highest_finalized = highest_finalized.clone();
		let client = net.lock().peers[peer_id].client().clone();

		wait_for.push(Box::pin(
			client
				.finality_notification_stream()
				.take_while(move |n| {
					let mut highest_finalized = highest_finalized.write();
					if *n.header.number() > *highest_finalized {
						*highest_finalized = *n.header.number();
					}
					future::ready(n.header.number() < &blocks)
				})
				.collect::<Vec<_>>()
				.map(|_| ()),
		));
	}

	// wait for all finalized on each.
	let wait_for = ::futures::future::join_all(wait_for);

	run_until_complete(wait_for, &net).await;
	let highest_finalized = *highest_finalized.read();
	highest_finalized
}

async fn run_to_completion(
	blocks: u64,
	net: Arc<Mutex<GrandpaTestNet>>,
	peers: &[Ed25519Keyring],
) -> u64 {
	run_to_completion_with(blocks, net, peers, |_| None).await
}

fn add_scheduled_change(builder: &mut impl BlockBuilderExt, change: ScheduledChange<BlockNumber>) {
	builder
		.push_deposit_log_digest_item(DigestItem::Consensus(
			GRANDPA_ENGINE_ID,
			sp_consensus_grandpa::ConsensusLog::ScheduledChange(change).encode(),
		))
		.unwrap();
}

fn add_forced_change(
	builder: &mut impl BlockBuilderExt,
	median_last_finalized: BlockNumber,
	change: ScheduledChange<BlockNumber>,
) {
	builder
		.push_deposit_log_digest_item(DigestItem::Consensus(
			GRANDPA_ENGINE_ID,
			sp_consensus_grandpa::ConsensusLog::ForcedChange(median_last_finalized, change)
				.encode(),
		))
		.unwrap();
}

#[tokio::test]
async fn finalize_3_voters_no_observers() {
	sp_tracing::try_init_simple();
	let peers = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 3, 0);
	tokio::spawn(initialize_grandpa(&mut net, peers));
	net.peer(0).push_blocks(20, false);
	net.run_until_sync().await;
	let hashof20 = net.peer(0).client().info().best_hash;

	for i in 0..3 {
		assert_eq!(net.peer(i).client().info().best_number, 20, "Peer #{} failed to sync", i);
		assert_eq!(net.peer(i).client().info().best_hash, hashof20, "Peer #{} failed to sync", i);
	}

	let net = Arc::new(Mutex::new(net));
	run_to_completion(20, net.clone(), peers).await;

	// all peers should have stored the justification for the best finalized block #20
	for peer_id in 0..3 {
		let client = net.lock().peers[peer_id].client().as_client();
		let justification =
			crate::aux_schema::best_justification::<_, Block>(&*client).unwrap().unwrap();

		assert_eq!(justification.justification.commit.target_number, 20);
	}
}

#[tokio::test]
async fn finalize_3_voters_1_full_observer() {
	let peers = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 3, 1);
	tokio::spawn(initialize_grandpa(&mut net, peers));

	tokio::spawn({
		let peer_id = 3;
		let net_service = net.peers[peer_id].network_service().clone();
		let sync = net.peers[peer_id].sync_service().clone();
		let link = net.peers[peer_id].data.lock().take().expect("link initialized at startup; qed");
		let notification_service = net.peers[peer_id]
			.take_notification_service(&grandpa_protocol_name::NAME.into())
			.unwrap();

		let grandpa_params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 32,
				keystore: None,
				name: Some(format!("peer#{}", peer_id)),
				local_role: Role::Authority,
				observer_enabled: true,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};

		run_grandpa_voter(grandpa_params).expect("all in order with client and network")
	});

	net.peer(0).push_blocks(20, false);

	let net = Arc::new(Mutex::new(net));
	let mut finality_notifications = Vec::new();

	for peer_id in 0..4 {
		let client = net.lock().peers[peer_id].client().clone();
		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &20))
				.for_each(move |_| future::ready(())),
		);
	}

	// wait for all finalized on each.
	let wait_for = futures::future::join_all(finality_notifications).map(|_| ());

	run_until_complete(wait_for, &net).await;

	// all peers should have stored the justification for the best finalized block #20
	for peer_id in 0..4 {
		let client = net.lock().peers[peer_id].client().as_client();
		let justification =
			crate::aux_schema::best_justification::<_, Block>(&*client).unwrap().unwrap();

		assert_eq!(justification.justification.commit.target_number, 20);
	}
}

#[tokio::test]
async fn transition_3_voters_twice_1_full_observer() {
	sp_tracing::try_init_simple();
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];

	let peers_b = &[Ed25519Keyring::Dave, Ed25519Keyring::Eve, Ed25519Keyring::Ferdie];

	let peers_c = &[Ed25519Keyring::Alice, Ed25519Keyring::Eve, Ed25519Keyring::Two];

	let observer = &[Ed25519Keyring::One];

	let all_peers = peers_a
		.iter()
		.chain(peers_b)
		.chain(peers_c)
		.chain(observer)
		.cloned()
		.collect::<HashSet<_>>(); // deduplicate

	let genesis_voters = make_ids(peers_a);

	let api = TestApi::new(genesis_voters);
	let net = Arc::new(Mutex::new(GrandpaTestNet::new(api, 8, 1)));

	let mut voters = Vec::new();
	for (peer_id, local_key) in all_peers.clone().into_iter().enumerate() {
		let keystore = create_keystore(local_key);

		let (net_service, link, sync, notification_service) = {
			let mut net = net.lock();
			let link =
				net.peers[peer_id].data.lock().take().expect("link initialized at startup; qed");
			(
				net.peers[peer_id].network_service().clone(),
				link,
				net.peers[peer_id].sync_service().clone(),
				net.peers[peer_id]
					.take_notification_service(&grandpa_protocol_name::NAME.into())
					.unwrap(),
			)
		};

		let grandpa_params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 32,
				keystore: Some(keystore),
				name: Some(format!("peer#{}", peer_id)),
				local_role: Role::Authority,
				observer_enabled: true,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};

		voters
			.push(run_grandpa_voter(grandpa_params).expect("all in order with client and network"));
	}

	net.lock().peer(0).push_blocks(1, false);
	net.lock().run_until_sync().await;

	for (i, peer) in net.lock().peers().iter().enumerate() {
		let full_client = peer.client().as_client();
		assert_eq!(full_client.chain_info().best_number, 1, "Peer #{} failed to sync", i);

		let set: AuthoritySet<Hash, BlockNumber> =
			crate::aux_schema::load_authorities(&*full_client).unwrap();

		assert_eq!(set.current(), (0, make_ids(peers_a).as_slice()));
		assert_eq!(set.pending_changes().count(), 0);
	}

	{
		let net = net.clone();
		let client = net.lock().peers[0].client().clone();
		let peers_c = *peers_c;

		// wait for blocks to be finalized before generating new ones
		let block_production = client
			.finality_notification_stream()
			.take_while(|n| future::ready(n.header.number() < &30))
			.for_each(move |n| {
				match n.header.number() {
					1 => {
						// first 14 blocks.
						net.lock().peer(0).push_blocks(13, false);
					},
					14 => {
						// generate transition at block 15, applied at 20.
						net.lock().peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
							add_scheduled_change(
								&mut builder,
								ScheduledChange { next_authorities: make_ids(peers_b), delay: 4 },
							);
							builder.build().unwrap().block
						});
						net.lock().peer(0).push_blocks(5, false);
					},
					20 => {
						// at block 21 we do another transition, but this time instant.
						// add more until we have 30.
						net.lock().peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
							add_scheduled_change(
								&mut builder,
								ScheduledChange { next_authorities: make_ids(&peers_c), delay: 0 },
							);
							builder.build().unwrap().block
						});
						net.lock().peer(0).push_blocks(9, false);
					},
					_ => {},
				}

				future::ready(())
			});

		tokio::spawn(block_production);
	}

	let mut finality_notifications = Vec::new();

	for voter in voters {
		tokio::spawn(voter);
	}

	for (peer_id, _) in all_peers.into_iter().enumerate() {
		let client = net.lock().peers[peer_id].client().clone();
		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &30))
				.for_each(move |_| future::ready(()))
				.map(move |()| {
					let full_client = client.as_client();
					let set: AuthoritySet<Hash, BlockNumber> =
						crate::aux_schema::load_authorities(&*full_client).unwrap();

					assert_eq!(set.current(), (2, make_ids(peers_c).as_slice()));
					assert_eq!(set.pending_changes().count(), 0);
				}),
		);
	}

	// wait for all finalized on each.
	let wait_for = ::futures::future::join_all(finality_notifications);

	run_until_complete(wait_for, &net).await;
}

#[tokio::test]
async fn justification_is_generated_periodically() {
	let peers = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 3, 0);
	tokio::spawn(initialize_grandpa(&mut net, peers));
	net.peer(0).push_blocks(32, false);
	net.run_until_sync().await;

	let hashof32 = net.peer(0).client().info().best_hash;

	let net = Arc::new(Mutex::new(net));
	run_to_completion(32, net.clone(), peers).await;

	// when block#32 (justification_generation_period) is finalized,
	// justification is required => generated
	for i in 0..3 {
		assert!(net.lock().peer(i).client().justifications(hashof32).unwrap().is_some());
	}
}

#[tokio::test]
async fn sync_justifications_on_change_blocks() {
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let peers_b = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let voters = make_ids(peers_b);

	// 4 peers, 3 of them are authorities and participate in grandpa
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api, 3, 1);
	let voters = initialize_grandpa(&mut net, peers_a);

	// add 20 blocks
	net.peer(0).push_blocks(20, false);

	// at block 21 we do add a transition which is instant
	let hashof21 = net
		.peer(0)
		.generate_blocks(1, BlockOrigin::File, |mut builder| {
			add_scheduled_change(
				&mut builder,
				ScheduledChange { next_authorities: make_ids(peers_b), delay: 0 },
			);
			builder.build().unwrap().block
		})
		.pop()
		.unwrap();

	// add more blocks on top of it (until we have 25)
	net.peer(0).push_blocks(4, false);
	net.run_until_sync().await;

	for i in 0..4 {
		assert_eq!(net.peer(i).client().info().best_number, 25, "Peer #{} failed to sync", i);
	}

	let net = Arc::new(Mutex::new(net));
	tokio::spawn(voters);
	run_to_completion(25, net.clone(), peers_a).await;

	// the first 3 peers are grandpa voters and therefore have already finalized
	// block 21 and stored a justification
	for i in 0..3 {
		assert!(net.lock().peer(i).client().justifications(hashof21).unwrap().is_some());
	}

	// the last peer should get the justification by syncing from other peers
	futures::future::poll_fn(move |cx| {
		if net.lock().peer(3).client().justifications(hashof21).unwrap().is_none() {
			net.lock().poll(cx);
			Poll::Pending
		} else {
			Poll::Ready(())
		}
	})
	.await;
}

#[tokio::test]
async fn finalizes_multiple_pending_changes_in_order() {
	sp_tracing::try_init_simple();

	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let peers_b = &[Ed25519Keyring::Dave, Ed25519Keyring::Eve, Ed25519Keyring::Ferdie];
	let peers_c = &[Ed25519Keyring::Dave, Ed25519Keyring::Alice, Ed25519Keyring::Bob];

	let all_peers = &[
		Ed25519Keyring::Alice,
		Ed25519Keyring::Bob,
		Ed25519Keyring::Charlie,
		Ed25519Keyring::Dave,
		Ed25519Keyring::Eve,
		Ed25519Keyring::Ferdie,
	];
	let genesis_voters = make_ids(peers_a);

	// 6 peers, 3 of them are authorities and participate in grandpa from genesis
	// but all of them will be part of the voter set eventually so they should be
	// all added to the network as authorities
	let api = TestApi::new(genesis_voters);
	let mut net = GrandpaTestNet::new(api, 6, 0);
	tokio::spawn(initialize_grandpa(&mut net, all_peers));

	// add 20 blocks
	net.peer(0).push_blocks(20, false);

	// at block 21 we do add a transition which is instant
	net.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: make_ids(peers_b), delay: 0 },
		);
		builder.build().unwrap().block
	});

	// add more blocks on top of it (until we have 25)
	net.peer(0).push_blocks(4, false);

	// at block 26 we add another which is enacted at block 30
	net.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: make_ids(peers_c), delay: 4 },
		);
		builder.build().unwrap().block
	});

	// add more blocks on top of it (until we have 30)
	net.peer(0).push_blocks(4, false);

	net.run_until_sync().await;

	// all peers imported both change blocks
	for i in 0..6 {
		assert_eq!(net.peer(i).client().info().best_number, 30, "Peer #{} failed to sync", i);
	}

	let net = Arc::new(Mutex::new(net));
	run_to_completion(30, net.clone(), all_peers).await;
}

#[tokio::test]
async fn force_change_to_new_set() {
	sp_tracing::try_init_simple();
	// two of these guys are offline.
	let genesis_authorities = &[
		Ed25519Keyring::Alice,
		Ed25519Keyring::Bob,
		Ed25519Keyring::Charlie,
		Ed25519Keyring::One,
		Ed25519Keyring::Two,
	];
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let api = TestApi::new(make_ids(genesis_authorities));

	let voters = make_ids(peers_a);
	let mut net = GrandpaTestNet::new(api, 3, 0);
	let voters_future = initialize_grandpa(&mut net, peers_a);
	let net = Arc::new(Mutex::new(net));

	net.lock().peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		// add a forced transition at block 12.
		add_forced_change(
			&mut builder,
			0,
			ScheduledChange { next_authorities: voters.clone(), delay: 10 },
		);

		// add a normal transition too to ensure that forced changes take priority.
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: make_ids(genesis_authorities), delay: 5 },
		);

		builder.build().unwrap().block
	});

	net.lock().peer(0).push_blocks(25, false);
	net.lock().run_until_sync().await;

	for (i, peer) in net.lock().peers().iter().enumerate() {
		assert_eq!(peer.client().info().best_number, 26, "Peer #{} failed to sync", i);

		let full_client = peer.client().as_client();
		let set: AuthoritySet<Hash, BlockNumber> =
			crate::aux_schema::load_authorities(&*full_client).unwrap();

		assert_eq!(set.current(), (1, voters.as_slice()));
		assert_eq!(set.pending_changes().count(), 0);
	}

	// it will only finalize if the forced transition happens.
	// we add_blocks after the voters are spawned because otherwise
	// the link-halves have the wrong AuthoritySet
	tokio::spawn(voters_future);
	run_to_completion(25, net, peers_a).await;
}

#[test]
fn recovery_frontier_reads_only_new_headers_and_discards_dead_forks() {
	type Header = <Block as BlockT>::Header;
	let header = |number, parent, tag| {
		Header::new(number, H256::from_low_u64_be(tag), H256::zero(), parent, Default::default())
	};
	let finalized = H256::from_low_u64_be(42);
	let first = header(2, finalized, 1);
	let left = header(3, first.hash(), 2);
	let right = header(3, first.hash(), 3);
	let extension = header(4, right.hash(), 4);
	let stale_base = header(1, H256::zero(), 5);
	let stale = header(2, stale_base.hash(), 6);
	let headers = [&first, &left, &right, &extension, &stale, &stale_base];
	let mut frontier = RecoveryFrontier {
		finalized,
		authority_state: [0; 32],
		hard_forks: Vec::new(),
		tips: Vec::new(),
		stale_tips: Vec::new(),
	};
	let scan = |frontier: &mut RecoveryFrontier<_>, leaves| {
		let mut reads = Vec::new();
		let signals = scan_recovery_forks::<Block, _>(
			frontier,
			1,
			leaves,
			|hash| {
				reads.push(hash);
				headers
					.iter()
					.find(|h| h.hash() == hash)
					.map(|h| (**h).clone())
					.ok_or_else(|| ClientError::UnknownBlock(format!("{hash:?}")))
			},
			|h| Some(h.hash()),
		)
		.unwrap();
		(reads, signals)
	};
	let (reads, signals) = scan(&mut frontier, vec![left.hash(), right.hash(), stale.hash()]);
	assert_eq!(reads.len(), 5);
	assert_eq!(signals.len(), 3);
	assert!(!signals.contains(&stale.hash()));
	let mut restored = RecoveryFrontier::decode_all(&mut &frontier.encode()[..]).unwrap();
	let (reads, _) = scan(&mut restored, vec![left.hash(), right.hash(), stale.hash()]);
	assert!(reads.is_empty());
	let (reads, signals) = scan(&mut restored, vec![left.hash(), extension.hash()]);
	assert_eq!(reads, vec![extension.hash()]);
	assert_eq!(signals, reads);
}

#[test]
fn pq_scan_stops_past_the_lookback_when_historical_state_is_pruned() {
	let tip: u64 = 1_000_000;
	let limit = u64::from(PQ_PRUNED_SCAN_LOOKBACK);
	assert!(!pq_scan_beyond_pruned_lookback(tip, tip));
	assert!(!pq_scan_beyond_pruned_lookback(tip, tip - 256));
	assert!(!pq_scan_beyond_pruned_lookback(tip, tip - limit));
	assert!(pq_scan_beyond_pruned_lookback(tip, tip - limit - 1));
	assert!(pq_scan_beyond_pruned_lookback(tip, 0));
	// Near genesis the whole chain is within the lookback, so nothing is skipped.
	assert!(!pq_scan_beyond_pruned_lookback(limit, 0));
	assert!(!pq_scan_beyond_pruned_lookback(5u64, 9u64));
}

#[tokio::test]
async fn startup_checkpoints_classical_forks_even_without_a_handoff() {
	let voters = make_ids(&[Ed25519Keyring::Alice]);
	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();
	for count in [3, 0, 2] {
		if count != 0 {
			net.peer(0).push_blocks(count, false);
		}
		let _ = net.make_block_import(peer.clone());
		let frontier: RecoveryFrontier<Hash> =
			aux_schema::load_decode(&*client, PQ_SCAN_KEY).unwrap().unwrap();
		assert_eq!(frontier.finalized, client.info().finalized_hash);
		assert_eq!(frontier.tips, vec![client.info().best_hash]);
	}
}

#[tokio::test]
async fn a_reverted_authority_database_invalidates_the_recovery_frontier() {
	let initial = make_ids(&[Ed25519Keyring::Alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq = AuthorityId::new(scheme, scheme.public_from_seed(&[9; 32]).unwrap()).unwrap();
	let mut net = GrandpaTestNet::new(TestApi::new(initial), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();
	let before = aux_schema::load_authorities::<_, Hash, BlockNumber>(&*client).unwrap();
	let hashes = net.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: vec![(pq.clone(), 1)], delay: 0 },
		);
		builder.build().unwrap().block
	});
	let (_, just, _) = net.make_block_import(peer.clone());
	assert_eq!(just.unwrap().on_start().await, vec![(hashes[0], 1)]);
	aux_schema::update_authority_set::<Block, _, _>(&before, None, |values| {
		client.insert_aux(values, None)
	})
	.unwrap();
	let (_, just, _) = net.make_block_import(peer);
	assert_eq!(just.unwrap().on_start().await, vec![(hashes[0], 1)]);
}

// PROTECTED_REGRESSION: startup restores a typed handoff missed by a legacy importer and finalizes
// with the mixed set; changes require explicit human approval.
#[tokio::test]
async fn late_upgrade_recovers_missed_mixed_handoff_and_finalizes_head() {
	let alice = Ed25519Keyring::Alice;
	let initial = make_ids(&[alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq = AuthorityId::new(scheme, scheme.public_from_seed(&[6; 32]).unwrap()).unwrap();
	let mixed = vec![(initial[0].0.clone(), 3), (pq, 1)];
	let mut net = GrandpaTestNet::new(TestApi::new(initial), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();
	let mut builder = BlockBuilderBuilder::new(&*client)
		.on_parent_block(client.info().genesis_hash)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: mixed.clone(), delay: 0 },
	);
	let block = builder.build().unwrap().block;
	let handoff = block.header.hash();
	// Import using the base client, preserving the exact legacy aux state with
	// no pending GRANDPA transition. Restart using the same block database.
	let mut params = BlockImportParams::new(BlockOrigin::File, block.header);
	params.body = Some(block.extrinsics);
	params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params).await.unwrap();
	assert_eq!(
		aux_schema::load_authorities::<_, Hash, BlockNumber>(&*client)
			.unwrap()
			.pending_changes()
			.count(),
		0
	);
	for _ in 0..2 {
		let (_, just, _) = net.make_block_import(peer.clone());
		assert_eq!(just.unwrap().on_start().await, vec![(handoff, 1)]);
	}
	let (importer, just, link) = net.make_block_import(peer.clone());
	let mut just = just.unwrap();
	let proof = |hash, number, set_id| {
		let vote = finality_grandpa::Precommit { target_hash: hash, target_number: number };
		let payload = sp_consensus_grandpa::localized_payload(
			1,
			set_id,
			&finality_grandpa::Message::Precommit(vote.clone()),
		);
		let commit = finality_grandpa::Commit {
			target_hash: hash,
			target_number: number,
			precommits: vec![finality_grandpa::SignedPrecommit {
				precommit: vote,
				signature: alice.sign(&payload).into(),
				id: alice.public().into(),
			}],
		};
		GrandpaJustification::from_commit(&client, 1, commit)
			.unwrap()
			.encode_with_legacy()
	};
	just.import_justification(handoff, 1, (GRANDPA_ENGINE_ID, proof(handoff, 1, 0)))
		.await
		.unwrap();
	assert_eq!(
		link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
		(1, mixed)
	);
	let block = BlockBuilderBuilder::new(&*client)
		.on_parent_block(handoff)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap()
		.build()
		.unwrap()
		.block;
	let head = block.header.hash();
	let mut params = BlockImportParams::new(BlockOrigin::File, block.header);
	params.body = Some(block.extrinsics);
	params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	importer.import_block(params).await.unwrap();
	just.import_justification(head, 2, (GRANDPA_ENGINE_ID, proof(head, 2, 1)))
		.await
		.unwrap();
	assert_eq!(client.info().best_hash, head);
	assert_eq!(client.info().finalized_hash, head);
}

// A v498 voter can finalize the handoff itself and stall. Replacing the binary must restore the set
// exactly once. PROTECTED_REGRESSION: changes require explicit human approval.
#[tokio::test]
async fn late_upgrade_recovers_a_handoff_at_the_finalized_tip() {
	use sc_client_api::backend::Finalizer;
	let initial = make_ids(&[Ed25519Keyring::Alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq = AuthorityId::new(scheme, scheme.public_from_seed(&[6; 32]).unwrap()).unwrap();
	let mixed = vec![(initial[0].0.clone(), 3), (pq, 1)];
	let mut net = GrandpaTestNet::new(TestApi::new(initial), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();
	let mut builder = BlockBuilderBuilder::new(&*client)
		.on_parent_block(client.info().genesis_hash)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: mixed.clone(), delay: 0 },
	);
	let block = builder.build().unwrap().block;
	let handoff = block.header.hash();
	let mut params = BlockImportParams::new(BlockOrigin::File, block.header);
	params.body = Some(block.extrinsics);
	params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params).await.unwrap();
	client.finalize_block(handoff, None, true).unwrap();
	for _ in 0..2 {
		let (_, _, link) = net.make_block_import(peer.clone());
		assert_eq!(
			link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
			(1, mixed.clone()),
		);
	}
}

#[tokio::test]
async fn allows_reimporting_change_blocks() {
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let peers_b = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let voters = make_ids(peers_a);
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api.clone(), 3, 0);

	let client = net.peer(0).client().clone();
	let (block_import, ..) = net.make_block_import(client.clone());

	let full_client = client.as_client();
	let mut builder = BlockBuilderBuilder::new(&*full_client)
		.on_parent_block(full_client.chain_info().best_hash)
		.fetch_parent_block_number(&*full_client)
		.unwrap()
		.build()
		.unwrap();

	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: make_ids(peers_b), delay: 0 },
	);
	let block = builder.build().unwrap().block;

	let block = || {
		let block = block.clone();
		let mut import = BlockImportParams::new(BlockOrigin::File, block.header);
		import.body = Some(block.extrinsics);
		import.fork_choice = Some(ForkChoiceStrategy::LongestChain);

		import
	};

	assert_eq!(
		block_import.import_block(block()).await.unwrap(),
		ImportResult::Imported(ImportedAux {
			needs_justification: true,
			clear_justification_requests: false,
			bad_justification: false,
			is_new_best: true,
			header_only: false,
		}),
	);

	assert_eq!(block_import.import_block(block()).await.unwrap(), ImportResult::AlreadyInChain);
}

async fn stage_partial_state_from_source(
	source_client: &PeersFullClient,
	target_client: &PeersFullClient,
	source_hash: Hash,
	target_header: &<Block as BlockT>::Header,
) {
	use sc_client_api::{
		partial_state::{PartialStateImport, PartialStateTarget, StateSyncChunkFor},
		ProofProvider,
	};

	target_client
		.begin_partial_state(PartialStateTarget {
			header: target_header.clone(),
			body: None,
			justifications: None,
		})
		.await
		.unwrap()
		.unwrap();
	let (proof, _) = source_client.read_proof_collection(source_hash, &[], usize::MAX).unwrap();
	let (values, completed, nodes) =
		target_client.verify_range_proof(*target_header.state_root(), proof, &[]).unwrap();
	assert_eq!(completed, 0, "test state should fit in a single state-sync chunk");
	target_client
		.import_partial_state(&StateSyncChunkFor::<Block> {
			block_hash: target_header.hash(),
			state_root: *target_header.state_root(),
			nodes,
			start: vec![],
			end: None,
			child_trie_copies: values.child_trie_copies(),
		})
		.unwrap();
}

async fn stage_partial_state_entries(
	target_client: &PeersFullClient,
	header: &<Block as BlockT>::Header,
	entries: &[(Vec<u8>, Vec<u8>)],
) {
	use sc_client_api::partial_state::{PartialStateImport, PartialStateTarget, StateSyncChunkFor};
	use sp_trie::{LayoutV1, MemoryDB, TrieDBMutBuilder, TrieMut};

	target_client
		.begin_partial_state(PartialStateTarget {
			header: header.clone(),
			body: None,
			justifications: None,
		})
		.await
		.unwrap()
		.unwrap();
	let mut nodes = MemoryDB::<sp_runtime::traits::BlakeTwo256>::default();
	let mut root = Default::default();
	{
		let mut trie = TrieDBMutBuilder::<LayoutV1<sp_runtime::traits::BlakeTwo256>>::new(
			&mut nodes,
			&mut root,
		)
		.build();
		for (k, v) in entries {
			trie.insert(k, v).unwrap();
		}
		trie.commit();
	}
	assert_eq!(root, *header.state_root());
	target_client
		.import_partial_state(&StateSyncChunkFor::<Block> {
			block_hash: header.hash(),
			state_root: *header.state_root(),
			nodes,
			start: vec![],
			end: None,
			child_trie_copies: vec![],
		})
		.unwrap();
}

// Light-state sync must restore already-finalized state without resetting the current voters,
// including after a forced handoff.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[tokio::test]
async fn known_finalized_header_imports_ordinary_state_before_and_after_forced_handoff() {
	use sc_client_api::{backend::Finalizer, BlockBackend};
	for force_handoff in [false, true] {
		let initial_voters = make_ids(&[Ed25519Keyring::Alice]);
		let recovered_voters = make_ids(&[Ed25519Keyring::Bob]);
		let mut source = GrandpaTestNet::new(TestApi::new(initial_voters.clone()), 0, 1);
		let mut target = GrandpaTestNet::new(TestApi::new(initial_voters.clone()), 0, 0);
		target.add_full_peer_with_config(FullPeerConfig {
			sync_mode: sc_network::config::SyncMode::LightState,
			notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
			..Default::default()
		});
		let target_peer = target.peer(0).client().clone();
		let client = target_peer.as_client();
		let (importer, _, link) = target.make_block_import(target_peer);
		let set = link.lock().as_ref().unwrap().shared_authority_set().clone();
		let source_client = source.peer(0).client().as_client();
		if force_handoff {
			source.peer(0).generate_blocks(1, BlockOrigin::File, |mut b| {
				add_forced_change(
					&mut b,
					0,
					ScheduledChange { next_authorities: recovered_voters.clone(), delay: 0 },
				);
				b.build().unwrap().block
			});
			let hash = source_client.info().best_hash;
			let mut first = BlockImportParams::new(
				BlockOrigin::File,
				source_client.header(hash).unwrap().unwrap(),
			);
			first.body = source_client.block_body(hash).unwrap();
			first.state_action = StateAction::Skip;
			first.fork_choice = Some(ForkChoiceStrategy::LongestChain);
			assert_matches!(importer.import_block(first).await.unwrap(), ImportResult::Imported(_));
		}
		let set_id = if force_handoff { 1 } else { 0 };
		let voters = if force_handoff { recovered_voters } else { initial_voters };
		assert_eq!(set.current_authority_list(), (set_id, voters.clone()));

		let hash = source.peer(0).push_blocks(1, false)[0];
		let header = source_client.header(hash).unwrap().unwrap();
		let mut headers_only =
			BlockImportParams::new(BlockOrigin::NetworkInitialSync, header.clone());
		headers_only.state_action = StateAction::Skip;
		headers_only.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		assert_matches!(
			importer.import_block(headers_only).await.unwrap(),
			ImportResult::Imported(_)
		);
		client.finalize_block(hash, None, true).unwrap();
		assert_eq!(client.info().finalized_hash, hash);
		assert!(client.storage_pairs(hash, None, None).is_err());
		assert_eq!(set.warp_sync_authority_set(&hash), None);

		// Restore the state through the same reimport operation as light-state sync.
		stage_partial_state_from_source(&source_client, &client, hash, &header).await;
		let mut import = BlockImportParams::new(BlockOrigin::NetworkInitialSync, header);
		import.import_existing = true;
		import.state_action = StateAction::ApplyChanges(StorageChanges::Import);
		import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		assert_matches!(importer.import_block(import).await.unwrap(), ImportResult::Imported(_));
		assert_eq!(client.info().finalized_hash, hash);
		assert!(client.storage_pairs(hash, None, None).unwrap().next().is_some());
		assert_eq!(set.current_authority_list(), (set_id, voters.clone()));
		let persisted: AuthoritySet<Hash, BlockNumber> =
			aux_schema::load_authorities(&*client).unwrap();
		assert_eq!(persisted.current(), (set_id, voters.as_slice()));
	}
}

#[tokio::test]
async fn unknown_snapshot_requires_a_verified_grandpa_target_before_import() {
	let authorities = vec![(Ed25519Keyring::Alice.public().into(), 1)];
	let mut source = GrandpaTestNet::new(TestApi::new(authorities.clone()), 0, 1);
	source.peer(0).push_blocks(1, false);
	let source_client = source.peer(0).client().as_client();
	let hash = source_client.info().best_hash;
	let header = source_client.header(hash).unwrap().unwrap();

	let mut target = GrandpaTestNet::new(TestApi::new(authorities), 0, 0);
	target.add_full_peer_with_config(FullPeerConfig {
		sync_mode: sc_network::config::SyncMode::Warp,
		notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
		..Default::default()
	});
	let peer = target.peer(0).client().clone();
	let client = peer.as_client();
	stage_partial_state_from_source(&source_client, &client, hash, &header).await;
	let mut import = BlockImportParams::new(BlockOrigin::NetworkInitialSync, header);
	import.state_action = StateAction::ApplyChanges(StorageChanges::Import);
	import.fork_choice = Some(ForkChoiceStrategy::LongestChain);

	let (block_import, _, _) = target.make_block_import(peer);
	let err = block_import.import_block(import).await.unwrap_err();
	assert!(err.to_string().contains("verified for its target hash"));
	assert_eq!(client.status(hash).unwrap(), sp_blockchain::BlockStatus::Unknown);
}

#[tokio::test]
async fn state_import_uses_warp_verified_authority_set() {
	let runtime_authorities =
		make_ids(&[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie]);
	let warp_authorities = make_ids(&[Ed25519Keyring::Dave, Ed25519Keyring::Eve]);
	let warp_set_id = 7;

	let mut source = GrandpaTestNet::new(TestApi::new(runtime_authorities.clone()), 0, 1);
	let target_hash = source.peer(0).push_blocks(1, false)[0];
	let source_client = source.peer(0).client().as_client();
	let target_header = source_client.header(target_hash).unwrap().unwrap();

	let mut target = GrandpaTestNet::new(TestApi::new(runtime_authorities), 0, 0);
	target.add_full_peer_with_config(FullPeerConfig {
		sync_mode: sc_network::config::SyncMode::Warp,
		notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
		..Default::default()
	});
	let target_peer_client = target.peer(0).client().clone();
	let target_client = target_peer_client.as_client();
	let (block_import, _, link) = target.make_block_import(target_peer_client);
	let authority_set = link.lock().as_ref().unwrap().shared_authority_set().clone();
	authority_set.set_warp_sync_authority_set(target_hash, warp_set_id, warp_authorities.clone());

	stage_partial_state_from_source(&source_client, &target_client, target_hash, &target_header)
		.await;
	let mut import = BlockImportParams::new(BlockOrigin::NetworkInitialSync, target_header);
	import.state_action = StateAction::ApplyChanges(StorageChanges::Import);
	import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	assert_matches!(block_import.import_block(import).await.unwrap(), ImportResult::Imported(_));

	assert_eq!(authority_set.inner().current(), (warp_set_id, warp_authorities.as_slice()),);
	assert_eq!(authority_set.warp_sync_authority_set(&target_hash), None);

	let persistent_data: PersistentData<Block> = aux_schema::load_persistent(
		&*target_client,
		target_client.info().genesis_hash,
		0,
		|| unreachable!(),
	)
	.unwrap();
	assert_eq!(
		persistent_data.authority_set.inner().current(),
		(warp_set_id, warp_authorities.as_slice()),
	);
	let voter_set_state = persistent_data.set_state.read();
	let completed_rounds = voter_set_state.completed_rounds();
	let expected_voters = warp_authorities.iter().map(|(id, _)| id.clone()).collect::<Vec<_>>();
	assert_eq!(completed_rounds.set_info(), (warp_set_id, expected_voters.as_slice()));
	assert_eq!(voter_set_state.last_completed_round().base, (target_hash, 1));
}

#[tokio::test]
async fn resumed_warp_sync_import_survives_restart_with_persisted_authority_set() {
	use crate::warp_proof::{HardForks, NetworkProvider, WarpSyncFragment};
	use sc_network_sync::strategy::warp::{EncodedProof, VerificationResult, WarpSyncProvider};

	let initial_voters = make_ids(&[Ed25519Keyring::Alice]);
	let next_voters = make_ids(&[Ed25519Keyring::Bob]);
	let mut source = GrandpaTestNet::new(TestApi::new(initial_voters.clone()), 0, 1);
	let source_client = source.peer(0).client().as_client();

	// Build a transition block (set 0 -> set 1) and a tip finalized by set 1.
	source.peer(0).generate_blocks(1, BlockOrigin::Own, |mut b| {
		add_scheduled_change(
			&mut b,
			ScheduledChange { next_authorities: next_voters.clone(), delay: 0 },
		);
		b.build().unwrap().block
	});
	let transition_hash = source_client.info().best_hash;
	let transition_header = source_client.header(transition_hash).unwrap().unwrap();
	let target_hash = source.peer(0).push_blocks(1, false)[0];
	let target_header = source_client.header(target_hash).unwrap().unwrap();

	let encoded_proof = EncodedProof(
		(
			vec![
				WarpSyncFragment::<Block> {
					header: transition_header.clone(),
					justification: crate::warp_proof::tests::sign_for_set(&transition_header, 0, Ed25519Keyring::Alice),
				},
				WarpSyncFragment::<Block> {
					header: target_header.clone(),
					justification: crate::warp_proof::tests::sign_for_set(&target_header, 1, Ed25519Keyring::Bob),
				},
			],
			true,
		)
			.encode(),
	);

	// First run: warp proof completes and partial state download is staged, then node restarts.
	let mut target = GrandpaTestNet::new(TestApi::new(initial_voters.clone()), 0, 0);
	target.add_full_peer_with_config(FullPeerConfig {
		sync_mode: sc_network::config::SyncMode::Warp,
		notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
		..Default::default()
	});
	let target_peer = target.peer(0).client().clone();
	let target_client = target_peer.as_client();
	let target_backend = target_peer.as_backend();
	let (_, _, first_link) = target.make_block_import(target_peer.clone());
	let first_authority_set = first_link.lock().as_ref().unwrap().shared_authority_set().clone();

	let provider = NetworkProvider::new(
		target_backend.clone(),
		first_authority_set,
		HardForks::new_hard_forked_authorities(vec![]),
	)
	.with_verified_state_import();
	let mut verifier = provider.create_verifier();
	let VerificationResult::Complete(verified_header, _) = verifier
		.verify(&encoded_proof)
		.expect("warp proof verifies and persists target authority set")
	else {
		panic!("expected Complete warp verification");
	};
	assert_eq!(verified_header.hash(), target_hash);
	stage_partial_state_from_source(&source_client, &target_client, target_hash, &target_header)
		.await;

	// Simulated restart: fresh SharedAuthoritySet + GrandpaBlockImport loaded from the same DB
	// has no in-memory warp_sync_authority_set, yet resuming the staged import must succeed.
	let (restarted_import, _, restarted_link) = target.make_block_import(target_peer);
	let restarted_authority_set =
		restarted_link.lock().as_ref().unwrap().shared_authority_set().clone();
	assert_eq!(restarted_authority_set.warp_sync_authority_set(&target_hash), None);

	// Unverified target hash must still be rejected even with another verified target persisted.
	let mut wrong_header = target_header.clone();
	wrong_header.number += 1;
	let mut wrong_import = BlockImportParams::new(BlockOrigin::NetworkInitialSync, wrong_header);
	wrong_import.state_action = StateAction::ApplyChanges(StorageChanges::Import);
	wrong_import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	let err = restarted_import.import_block(wrong_import).await.unwrap_err();
	assert!(err.to_string().contains("verified for its target hash"));

	// Resuming the interrupted warp target import succeeds from the persisted authority set.
	let mut resumed_import =
		BlockImportParams::new(BlockOrigin::NetworkInitialSync, target_header);
	resumed_import.state_action = StateAction::ApplyChanges(StorageChanges::Import);
	resumed_import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	assert_matches!(
		restarted_import.import_block(resumed_import).await.unwrap(),
		ImportResult::Imported(_)
	);

	assert_eq!(restarted_authority_set.inner().current(), (1, next_voters.as_slice()));
	assert_eq!(
		target_client.get_aux(aux_schema::WARP_SYNC_AUTHORITY_SET_KEY).unwrap(),
		None,
	);
	let persistent_data: PersistentData<Block> = aux_schema::load_persistent(
		&*target_client,
		target_client.info().genesis_hash,
		0,
		|| unreachable!(),
	)
	.unwrap();
	assert_eq!(persistent_data.authority_set.inner().current(), (1, next_voters.as_slice()));
}

// A restart resumes an interrupted warp state download only if the checkpoint and authority
// configuration is the one the recorded download was verified under.
#[tokio::test]
async fn resumed_warp_download_is_abandoned_when_the_checkpoint_configuration_changed() {
	use crate::warp_proof::{HardForks, NetworkProvider, WarpSyncFragment};
	use sc_client_api::partial_state::PartialStateImport;
	use sc_network_sync::{
		mock::MockBlockDownloader,
		strategy::{
			chain_sync::GapSyncBodyPolicy,
			polkadot::{PolkadotSyncingStrategy, PolkadotSyncingStrategyConfig},
			warp::{EncodedProof, VerificationResult, WarpSyncConfig, WarpSyncProvider},
		},
	};

	let initial_voters = make_ids(&[Ed25519Keyring::Alice]);
	let next_voters = make_ids(&[Ed25519Keyring::Bob]);
	let mut source = GrandpaTestNet::new(TestApi::new(initial_voters.clone()), 0, 1);
	let source_client = source.peer(0).client().as_client();
	source.peer(0).generate_blocks(1, BlockOrigin::Own, |mut b| {
		add_scheduled_change(
			&mut b,
			ScheduledChange { next_authorities: next_voters.clone(), delay: 0 },
		);
		b.build().unwrap().block
	});
	let transition_hash = source_client.info().best_hash;
	let transition_header = source_client.header(transition_hash).unwrap().unwrap();
	let target_hash = source.peer(0).push_blocks(1, false)[0];
	let target_header = source_client.header(target_hash).unwrap().unwrap();
	let encoded_proof = EncodedProof(
		(
			vec![
				WarpSyncFragment::<Block> {
					header: transition_header.clone(),
					justification: crate::warp_proof::tests::sign_for_set(
						&transition_header,
						0,
						Ed25519Keyring::Alice,
					),
				},
				WarpSyncFragment::<Block> {
					header: target_header.clone(),
					justification: crate::warp_proof::tests::sign_for_set(
						&target_header,
						1,
						Ed25519Keyring::Bob,
					),
				},
			],
			true,
		)
			.encode(),
	);

	// First run: the warp proof completes without a checkpoint and the state download is staged.
	let mut target = GrandpaTestNet::new(TestApi::new(initial_voters.clone()), 0, 0);
	target.add_full_peer_with_config(FullPeerConfig {
		sync_mode: sc_network::config::SyncMode::Warp,
		notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
		..Default::default()
	});
	let target_peer = target.peer(0).client().clone();
	let target_client = target_peer.as_client();
	let target_backend = target_peer.as_backend();
	let (_, _, link) = target.make_block_import(target_peer.clone());
	let authority_set = link.lock().as_ref().unwrap().shared_authority_set().clone();
	let provider = |checkpoint: Option<(Hash, BlockNumber)>| {
		let mut provider = NetworkProvider::new(
			target_backend.clone(),
			authority_set.clone(),
			HardForks::new_hard_forked_authorities(vec![]),
		)
		.with_verified_state_import();
		if let Some(block) = checkpoint {
			provider = provider.with_required_checkpoint(block);
		}
		Arc::new(provider) as Arc<dyn WarpSyncProvider<Block>>
	};
	let mut verifier = provider(None).create_verifier();
	let VerificationResult::Complete(verified_header, _) =
		verifier.verify(&encoded_proof).expect("warp proof verifies")
	else {
		panic!("expected Complete warp verification");
	};
	assert_eq!(verified_header.hash(), target_hash);
	stage_partial_state_from_source(&source_client, &target_client, target_hash, &target_header)
		.await;

	let restart = |provider: Arc<dyn WarpSyncProvider<Block>>| {
		PolkadotSyncingStrategy::new(
			PolkadotSyncingStrategyConfig {
				mode: sc_network::config::SyncMode::Warp,
				max_parallel_downloads: 1,
				max_blocks_per_request: 64,
				min_peers_to_start_warp_sync: None,
				metrics_registry: None,
				state_request_protocol_name: "/state/2".into(),
				block_downloader: Arc::new(MockBlockDownloader::new()),
				gap_sync_body_policy: Arc::new(|| Ok(GapSyncBodyPolicy::HeadersOnly)),
			},
			target_client.clone(),
			Some(WarpSyncConfig::WithProvider(provider)),
			None,
		)
		.unwrap();
	};

	// Restart with the same configuration: the recorded download is resumed.
	restart(provider(None));
	assert!(target_client.resumable_partial_state().unwrap().is_some(), "same configuration resumes");

	// Restart with a newly configured checkpoint: the recorded download is abandoned.
	restart(provider(Some((transition_hash, *transition_header.number()))));
	assert!(
		target_client.resumable_partial_state().unwrap().is_none(),
		"a newly configured checkpoint abandons the recorded download",
	);
}

// An unresolved handoff must not be discarded during snapshot import, even with verified voters.
// A later verified target with no pending handoff must still initialize the voter (#7).
// PROTECTED_REGRESSION: changes require explicit human approval.
#[tokio::test]
async fn non_warp_snapshot_with_pending_change_rejects_before_finalizing() {
	let runtime_authorities =
		make_ids(&[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie]);
	let warp_authorities = make_ids(&[Ed25519Keyring::Dave, Ed25519Keyring::Eve]);
	let warp_set_id = 9;

	let mut source = GrandpaTestNet::new(TestApi::new(runtime_authorities.clone()), 0, 1);
	let target_hash = source.peer(0).push_blocks(1, false)[0];
	let source_client = source.peer(0).client().as_client();
	let mut target_header = source_client.header(target_hash).unwrap().unwrap();
	let mut key_values: Vec<(Vec<u8>, Vec<u8>)> = source_client
		.storage_pairs(target_hash, None, None)
		.unwrap()
		.map(|(key, value)| (key.0, value.0))
		.collect();
	let pending_change_key =
		[sp_core::hashing::twox_128(b"Grandpa"), sp_core::hashing::twox_128(b"PendingChange")]
			.concat();
	key_values
		.push((pending_change_key, (1u64, 1u64, warp_authorities.clone(), Some(0u64)).encode()));
	target_header.state_root =
		<sp_runtime::traits::BlakeTwo256 as sp_runtime::traits::Hash>::trie_root(
			key_values.clone(),
			sp_runtime::StateVersion::V1,
		);
	let target_hash = target_header.hash();

	let make_import = |header: <Block as BlockT>::Header| {
		let mut import = BlockImportParams::new(BlockOrigin::NetworkInitialSync, header);
		import.state_action = StateAction::ApplyChanges(StorageChanges::Import);
		import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		import
	};

	// Warp clients start without executing genesis, so the state database
	// can import a later verified snapshot across the missing block range.
	let mut target = GrandpaTestNet::new(TestApi::new(runtime_authorities.clone()), 0, 0);
	target.add_full_peer_with_config(FullPeerConfig {
		sync_mode: sc_network::config::SyncMode::Warp,
		notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
		..Default::default()
	});
	let target_peer_client = target.peer(0).client().clone();
	let target_client = target_peer_client.as_client();
	let (block_import, _, link) = target.make_block_import(target_peer_client);
	let authority_set = link.lock().as_ref().unwrap().shared_authority_set().clone();

	// Non-warp snapshot import must fail before touching local block/finality state.
	stage_partial_state_entries(&target_client, &target_header, &key_values).await;
	let err = block_import
		.import_block(make_import(target_header.clone()))
		.await
		.unwrap_err();
	assert!(err.to_string().contains("PendingChange"), "unexpected error: {err}");
	assert_eq!(target_client.status(target_hash).unwrap(), sp_blockchain::BlockStatus::Unknown);
	assert_eq!(target_client.info().finalized_number, 0);
	assert_eq!(authority_set.inner().current(), (0, runtime_authorities.as_slice()));

	// Authenticating the current signers does not authenticate the pending handoff.
	authority_set.set_warp_sync_authority_set(target_hash, 0, runtime_authorities.clone());
	stage_partial_state_entries(&target_client, &target_header, &key_values).await;
	let err = block_import
		.import_block(make_import(target_header))
		.await
		.unwrap_err();
	assert!(err.to_string().contains("PendingChange"), "unexpected error: {err}");
	assert_eq!(target_client.status(target_hash).unwrap(), sp_blockchain::BlockStatus::Unknown);
	assert_eq!(target_client.info().finalized_number, 0);
	assert_eq!(authority_set.inner().current(), (0, runtime_authorities.as_slice()));

	// A fresh verified snapshot after enactment can initialize the recovered voters.
	let later_hash = source.peer(0).push_blocks(1, false)[0];
	let mut later_header = source_client.header(later_hash).unwrap().unwrap();
	later_header.parent_hash = target_hash;
	let later_hash = later_header.hash();
	authority_set.set_warp_sync_authority_set(later_hash, warp_set_id, warp_authorities.clone());
	stage_partial_state_from_source(
		&source_client,
		&target_client,
		source_client.info().best_hash,
		&later_header,
	)
	.await;
	assert_matches!(
		block_import.import_block(make_import(later_header)).await.unwrap(),
		ImportResult::Imported(_)
	);
	assert_eq!(target_client.info().finalized_hash, later_hash);
	assert_eq!(authority_set.inner().current(), (warp_set_id, warp_authorities.as_slice()));
}

#[tokio::test]
async fn rejected_old_block_without_changes() {
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let peers_b = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let voters = make_ids(peers_a);
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api.clone(), 3, 0);

	// Finalize block 2.
	let hashes = net.peer(0).push_blocks(2, false);
	net.peer(0).client().finalize_block(hashes[1], None, false).unwrap();

	let client = net.peer(0).client().clone();
	let (block_import, _, link) = net.make_block_import(client.clone());
	let link = link.lock().take().unwrap();

	let full_client = client.as_client();
	assert_eq!(full_client.chain_info().finalized_number, 2);

	// Add a fork at block 1 with a scheduled change.
	let mut builder = BlockBuilderBuilder::new(&*full_client)
		.on_parent_block(full_client.chain_info().genesis_hash)
		.with_parent_block_number(0)
		.build()
		.unwrap();
	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: make_ids(peers_b), delay: 0 },
	);
	let block = builder.build().unwrap().block;

	let mut import = BlockImportParams::new(BlockOrigin::File, block.header);
	import.justifications = Some(Justifications::from((GRANDPA_ENGINE_ID, Vec::new())));
	import.body = Some(block.extrinsics);
	import.fork_choice = Some(ForkChoiceStrategy::Custom(false));

	let changes_before = link.shared_authority_set().authority_set_changes();
	assert!(block_import.import_block(import).await.is_err());

	assert_eq!(changes_before, link.shared_authority_set().authority_set_changes());
}

#[tokio::test]
async fn test_bad_justification() {
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let peers_b = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let voters = make_ids(peers_a);
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api.clone(), 3, 0);

	let client = net.peer(0).client().clone();
	let (block_import, ..) = net.make_block_import(client.clone());

	let full_client = client.as_client();
	let mut builder = BlockBuilderBuilder::new(&*full_client)
		.on_parent_block(full_client.chain_info().best_hash)
		.fetch_parent_block_number(&*full_client)
		.unwrap()
		.build()
		.unwrap();

	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: make_ids(peers_b), delay: 0 },
	);

	let block = builder.build().unwrap().block;

	let block = || {
		let block = block.clone();
		let mut import = BlockImportParams::new(BlockOrigin::File, block.header);
		import.justifications = Some(Justifications::from((GRANDPA_ENGINE_ID, Vec::new())));
		import.body = Some(block.extrinsics);
		import.fork_choice = Some(ForkChoiceStrategy::LongestChain);

		import
	};

	assert_eq!(
		block_import.import_block(block()).await.unwrap(),
		ImportResult::Imported(ImportedAux {
			needs_justification: true,
			clear_justification_requests: false,
			bad_justification: true,
			is_new_best: true,
			..Default::default()
		}),
	);

	assert_eq!(block_import.import_block(block()).await.unwrap(), ImportResult::AlreadyInChain);
}

#[tokio::test]
async fn voter_persists_its_votes() {
	use futures::future;
	use std::sync::atomic::{AtomicUsize, Ordering};

	sp_tracing::try_init_simple();

	// we have two authorities but we'll only be running the voter for alice
	// we are going to be listening for the prevotes it casts
	let peers = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let voters = make_ids(peers);

	// alice has a chain with 20 blocks
	let mut net = GrandpaTestNet::new(TestApi::new(voters.clone()), 2, 0);

	// create the communication layer for bob, but don't start any
	// voter. instead we'll listen for the prevote that alice casts
	// and cast our own manually
	let bob_keystore = create_keystore(peers[1]);
	let bob_network = {
		let config = Config {
			gossip_duration: TEST_GOSSIP_DURATION,
			justification_generation_period: 32,
			keystore: Some(bob_keystore.clone()),
			name: Some(format!("peer#{}", 1)),
			local_role: Role::Authority,
			observer_enabled: true,
			telemetry: None,
			protocol_name: grandpa_protocol_name::NAME.into(),
		};

		let set_state = {
			let bob_client = net.peer(1).client().clone();
			let (_, _, link) = net.make_block_import(bob_client);
			let LinkHalf { persistent_data, .. } = link.lock().take().unwrap();
			let PersistentData { set_state, .. } = persistent_data;
			set_state
		};

		communication::NetworkBridge::new(
			net.peers[1].network_service().clone(),
			net.peers[1].sync_service().clone(),
			net.peers[1]
				.take_notification_service(&grandpa_protocol_name::NAME.into())
				.unwrap(),
			config.clone(),
			set_state,
			None,
			None,
		)
	};

	// spawn two voters for alice.
	// half-way through the test, we stop one and start the other.
	let (alice_voter1, abort) = future::abortable({
		let keystore = create_keystore(peers[0]);

		let (net_service, link) = {
			// temporary needed for some reason
			let link = net.peers[0].data.lock().take().expect("link initialized at startup; qed");
			(net.peers[0].network_service().clone(), link)
		};
		let sync = net.peers[0].sync_service().clone();
		let notification_service = net.peers[0]
			.take_notification_service(&grandpa_protocol_name::NAME.into())
			.unwrap();

		let grandpa_params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 32,
				keystore: Some(keystore),
				name: Some(format!("peer#{}", 0)),
				local_role: Role::Authority,
				observer_enabled: true,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: VotingRulesBuilder::default().build(),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};

		run_grandpa_voter(grandpa_params).expect("all in order with client and network")
	});

	fn alice_voter2(
		peers: &[Ed25519Keyring],
		net: Arc<Mutex<GrandpaTestNet>>,
	) -> impl Future<Output = ()> + Send {
		let keystore = create_keystore(peers[0]);
		let mut net = net.lock();

		// we add a new peer to the test network and we'll use
		// the network service of this new peer
		net.add_authority_peer();
		let net_service = net.peers[2].network_service().clone();
		let sync = net.peers[2].sync_service().clone();
		let notification_service = net.peers[2]
			.take_notification_service(&grandpa_protocol_name::NAME.into())
			.unwrap();
		// but we'll reuse the client from the first peer (alice_voter1)
		// since we want to share the same database, so that we can
		// read the persisted state after aborting alice_voter1.
		let alice_client = net.peer(0).client().clone();

		let (_block_import, _, link) = net.make_block_import(alice_client);
		let link = link.lock().take().unwrap();

		let grandpa_params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 32,
				keystore: Some(keystore),
				name: Some(format!("peer#{}", 0)),
				local_role: Role::Authority,
				observer_enabled: true,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: VotingRulesBuilder::default().build(),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};

		run_grandpa_voter(grandpa_params)
			.expect("all in order with client and network")
			.map(move |r| {
				// we need to keep the block_import alive since it owns the
				// sender for the voter commands channel, if that gets dropped
				// then the voter will stop
				drop(_block_import);
				r
			})
	}

	tokio::spawn(alice_voter1);

	net.peer(0).push_blocks(20, false);
	net.run_until_sync().await;

	assert_eq!(net.peer(0).client().info().best_number, 20, "Peer #{} failed to sync", 0);

	let net = Arc::new(Mutex::new(net));

	let (exit_tx, exit_rx) = futures::channel::oneshot::channel::<()>();

	{
		let (round_rx, round_tx) = bob_network.round_communication(
			Some((peers[1].public().into(), bob_keystore).into()),
			communication::Round(1),
			communication::SetId(0),
			Arc::new(VoterSet::new(voters).unwrap()),
			HasVoted::No,
			crate::authorities::PqGrandpaActivation::Legacy(None),
		);

		tokio::spawn(bob_network);

		let round_tx = Arc::new(Mutex::new(round_tx));
		let exit_tx = Arc::new(Mutex::new(Some(exit_tx)));

		let net = net.clone();
		let state = Arc::new(AtomicUsize::new(0));

		tokio::spawn(round_rx.for_each(move |signed| {
			let net2 = net.clone();
			let net = net.clone();
			let abort = abort.clone();
			let round_tx = round_tx.clone();
			let state = state.clone();
			let exit_tx = exit_tx.clone();

			async move {
				if state.compare_exchange(0, 1, Ordering::SeqCst, Ordering::SeqCst).unwrap() == 0 {
					// the first message we receive should be a prevote from alice.
					let prevote = match signed.message {
						finality_grandpa::Message::Prevote(prevote) => prevote,
						_ => panic!("voter should prevote."),
					};

					// its chain has 20 blocks and the voter targets 3/4 of the
					// unfinalized chain, so the vote should be for block 15
					assert_eq!(prevote.target_number, 15);

					// we push 20 more blocks to alice's chain
					net.lock().peer(0).push_blocks(20, false);

					let interval =
						futures::stream::unfold(Delay::new(Duration::from_millis(200)), |delay| {
							Box::pin(async move {
								delay.await;
								Some(((), Delay::new(Duration::from_millis(200))))
							})
						});

					interval
						.take_while(move |_| {
							future::ready(net2.lock().peer(1).client().info().best_number != 40)
						})
						.for_each(|_| future::ready(()))
						.await;

					let block_30_hash =
						net.lock().peer(0).client().as_client().hash(30).unwrap().unwrap();

					// we restart alice's voter
					abort.abort();
					tokio::spawn(alice_voter2(peers, net.clone()));

					// and we push our own prevote for block 30
					let prevote =
						finality_grandpa::Prevote { target_number: 30, target_hash: block_30_hash };

					// One should either be calling `Sink::send` or `Sink::start_send` followed
					// by `Sink::poll_complete` to make sure items are being flushed. Given that
					// we send in a loop including a delay until items are received, this can be
					// ignored for the sake of reduced complexity.
					Pin::new(&mut *round_tx.lock())
						.start_send(finality_grandpa::Message::Prevote(prevote))
						.unwrap();
				} else if state.compare_exchange(1, 2, Ordering::SeqCst, Ordering::SeqCst).unwrap() ==
					1
				{
					// the next message we receive should be our own prevote
					let prevote = match signed.message {
						finality_grandpa::Message::Prevote(prevote) => prevote,
						_ => panic!("We should receive our own prevote."),
					};

					// targeting block 30
					assert!(prevote.target_number == 30);

				// after alice restarts it should send its previous prevote
				// therefore we won't ever receive it again since it will be a
				// known message on the gossip layer
				} else if state.compare_exchange(2, 3, Ordering::SeqCst, Ordering::SeqCst).unwrap() ==
					2
				{
					// we then receive a precommit from alice for block 15
					// even though we casted a prevote for block 30
					let precommit = match signed.message {
						finality_grandpa::Message::Precommit(precommit) => precommit,
						_ => panic!("voter should precommit."),
					};

					assert!(precommit.target_number == 15);

					// signal exit
					exit_tx.clone().lock().take().unwrap().send(()).unwrap();
				} else {
					panic!()
				}
			}
		}));
	}

	run_until_complete(exit_rx.into_future(), &net).await;
}

#[tokio::test]
async fn finalize_3_voters_1_light_observer() {
	sp_tracing::try_init_simple();
	let authorities = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let voters = make_ids(authorities);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 3, 1);
	let voters = initialize_grandpa(&mut net, authorities);
	let notification_service = net.peers[3]
		.take_notification_service(&grandpa_protocol_name::NAME.into())
		.unwrap();
	let observer = observer::run_grandpa_observer(
		Config {
			gossip_duration: TEST_GOSSIP_DURATION,
			justification_generation_period: 32,
			keystore: None,
			name: Some("observer".to_string()),
			local_role: Role::Full,
			observer_enabled: true,
			telemetry: None,
			protocol_name: grandpa_protocol_name::NAME.into(),
		},
		net.peers[3].data.lock().take().expect("link initialized at startup; qed"),
		net.peers[3].network_service().clone(),
		net.peers[3].sync_service().clone(),
		notification_service,
	)
	.unwrap();
	net.peer(0).push_blocks(20, false);
	net.run_until_sync().await;

	for i in 0..4 {
		assert_eq!(net.peer(i).client().info().best_number, 20, "Peer #{} failed to sync", i);
	}

	let net = Arc::new(Mutex::new(net));

	tokio::spawn(voters);
	tokio::spawn(observer);
	run_to_completion(20, net.clone(), authorities).await;
}

#[tokio::test]
async fn voter_catches_up_to_latest_round_when_behind() {
	sp_tracing::try_init_simple();

	let peers = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let voters = make_ids(peers);

	let net = GrandpaTestNet::new(TestApi::new(voters), 2, 0);

	let net = Arc::new(Mutex::new(net));
	let mut finality_notifications = Vec::new();

	let voter = |keystore,
	             peer_id,
	             link,
	             net: Arc<Mutex<GrandpaTestNet>>|
	 -> Pin<Box<dyn Future<Output = ()> + Send>> {
		let mut net = net.lock();
		let grandpa_params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 32,
				keystore,
				name: Some(format!("peer#{}", peer_id)),
				local_role: Role::Authority,
				observer_enabled: true,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net.peer(peer_id).network_service().clone(),
			sync: net.peer(peer_id).sync_service().clone(),
			notification_service: net
				.peer(peer_id)
				.take_notification_service(&grandpa_protocol_name::NAME.into())
				.unwrap(),
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};

		Box::pin(run_grandpa_voter(grandpa_params).expect("all in order with client and network"))
	};

	// spawn authorities
	for (peer_id, key) in peers.iter().enumerate() {
		let (client, link) = {
			let net = net.lock();
			let link =
				net.peers[peer_id].data.lock().take().expect("link initialized at startup; qed");
			(net.peers[peer_id].client().clone(), link)
		};

		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &50))
				.for_each(move |_| future::ready(())),
		);

		let keystore = create_keystore(*key);

		let voter = voter(Some(keystore), peer_id, link, net.clone());

		tokio::spawn(voter);
	}

	net.lock().peer(0).push_blocks(50, false);
	net.lock().run_until_sync().await;

	// wait for them to finalize block 50. since they'll vote on 3/4 of the
	// unfinalized chain it will take at least 4 rounds to do it.
	let wait_for_finality = ::futures::future::join_all(finality_notifications);

	// spawn a new voter, it should be behind by at least 4 rounds and should be
	// able to catch up to the latest round
	let test = {
		let net = net.clone();

		wait_for_finality.then(move |_| {
			net.lock().add_authority_peer();

			let link = {
				let net = net.lock();
				let mut link = net.peers[2].data.lock();
				link.take().expect("link initialized at startup; qed")
			};
			let set_state = link.persistent_data.set_state.clone();
			tokio::spawn(voter(None, 2, link, net.clone()));

			let start_time = std::time::Instant::now();
			let timeout = Duration::from_secs(5 * 60);
			let wait_for_catch_up_and_cleanup = futures::future::poll_fn(move |_| {
				// The voter will start at round 1 and since everyone else is
				// already at a later round the only way to get to round 4 (or
				// later) is by issuing a catch up request. Once its background
				// rounds conclude, no completed round may remain tracked as live.
				let caught_up_and_clean = match &*set_state.read() {
					VoterSetState::Live { completed_rounds, current_rounds } => {
						let last_completed = completed_rounds.last().number;
						last_completed >= 4 &&
							current_rounds.keys().all(|round| *round > last_completed)
					},
					VoterSetState::Paused { .. } => false,
				};

				if caught_up_and_clean {
					Poll::Ready(())
				} else if start_time.elapsed() > timeout {
					panic!("Timed out while waiting for catch up cleanup")
				} else {
					Poll::Pending
				}
			});

			wait_for_catch_up_and_cleanup
		})
	};

	let drive_to_completion = futures::future::poll_fn(|cx| {
		net.lock().poll(cx);
		Poll::<()>::Pending
	});
	future::select(test, drive_to_completion).await;
}

type TestEnvironment<N, S, SC, VR> =
	Environment<substrate_test_runtime_client::Backend, Block, TestClient, N, S, SC, VR>;

fn test_environment_with_select_chain<N, S, VR, SC>(
	link: &TestLinkHalf,
	keystore: Option<KeystorePtr>,
	network_service: N,
	sync_service: S,
	notification_service: Box<dyn NotificationService>,
	select_chain: SC,
	voting_rule: VR,
) -> TestEnvironment<N, S, SC, VR>
where
	N: NetworkT<Block>,
	S: SyncingT<Block>,
	VR: VotingRule<Block, TestClient>,
{
	let PersistentData { ref authority_set, ref set_state, .. } = link.persistent_data;

	let config = Config {
		gossip_duration: TEST_GOSSIP_DURATION,
		justification_generation_period: 32,
		keystore,
		name: None,
		local_role: Role::Authority,
		observer_enabled: true,
		telemetry: None,
		protocol_name: grandpa_protocol_name::NAME.into(),
	};

	let network = NetworkBridge::new(
		network_service.clone(),
		sync_service,
		notification_service,
		config.clone(),
		set_state.clone(),
		None,
		None,
	);

	Environment {
		authority_set: authority_set.clone(),
		config: config.clone(),
		client: link.client.clone(),
		select_chain,
		set_id: authority_set.set_id(),
		voter_set_state: set_state.clone(),
		voters: Arc::new(authority_set.current_authorities()),
		network,
		voting_rule,
		metrics: None,
		justification_sender: None,
		telemetry: None,
		_phantom: PhantomData,
		offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(RejectAllTxPool::default()),
	}
}

fn test_environment<N, S, VR>(
	link: &TestLinkHalf,
	keystore: Option<KeystorePtr>,
	network_service: N,
	sync_service: S,
	notification_service: Box<dyn NotificationService>,
	voting_rule: VR,
) -> TestEnvironment<N, S, LongestChain<substrate_test_runtime_client::Backend, Block>, VR>
where
	N: NetworkT<Block>,
	S: SyncingT<Block>,
	VR: VotingRule<Block, TestClient>,
{
	test_environment_with_select_chain(
		link,
		keystore,
		network_service,
		sync_service,
		notification_service,
		link.select_chain.clone(),
		voting_rule,
	)
}

#[tokio::test]
async fn grandpa_environment_respects_voting_rules() {
	use finality_grandpa::voter::Environment;

	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0);
	let network_service = peer.network_service().clone();
	let sync_service = peer.sync_service().clone();
	let mut notification_service =
		peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
	let link = peer.data.lock().take().unwrap();

	// add 21 blocks
	let hashes = peer.push_blocks(21, false);

	// create an environment with no voting rule restrictions
	let unrestricted_env = test_environment(
		&link,
		None,
		network_service.clone(),
		sync_service.clone(),
		notification_service.clone().unwrap(),
		(),
	);

	// another with 3/4 unfinalized chain voting rule restriction
	let three_quarters_env = test_environment(
		&link,
		None,
		network_service.clone(),
		sync_service.clone(),
		notification_service.clone().unwrap(),
		voting_rule::ThreeQuartersOfTheUnfinalizedChain,
	);

	// and another restricted with the default voting rules: i.e. 3/4 rule and
	// always below best block
	let default_env = test_environment(
		&link,
		None,
		network_service.clone(),
		sync_service,
		notification_service,
		VotingRulesBuilder::default().build(),
	);

	// the unrestricted environment should just return the best block
	assert_eq!(
		unrestricted_env
			.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		21,
	);

	// both the other environments should return block 16, which is 3/4 of the
	// way in the unfinalized chain
	assert_eq!(
		three_quarters_env
			.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		16,
	);

	assert_eq!(
		default_env
			.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		16,
	);

	// we finalize block 19 with block 21 being the best block
	peer.client().finalize_block(hashes[18], None, false).unwrap();

	// the 3/4 environment should propose block 21 for voting
	assert_eq!(
		three_quarters_env
			.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		21,
	);

	// while the default environment will always still make sure we don't vote
	// on the best block (2 behind)
	assert_eq!(
		default_env
			.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		19,
	);

	// we finalize block 21 with block 21 being the best block
	let hashof21 = hashes[20];
	peer.client().finalize_block(hashof21, None, false).unwrap();

	// even though the default environment will always try to not vote on the
	// best block, there's a hard rule that we can't cast any votes lower than
	// the given base (#21).
	assert_eq!(
		default_env
			.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		21,
	);
}

#[tokio::test]
async fn grandpa_environment_passes_actual_best_block_to_voting_rules() {
	// NOTE: this is a "regression" test since initially we were not passing the
	// best block to the voting rules
	use finality_grandpa::voter::Environment;

	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0);
	let network_service = peer.network_service().clone();
	let sync_service = peer.sync_service().clone();
	let notification_service =
		peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
	let link = peer.data.lock().take().unwrap();
	let client = peer.client().as_client().clone();
	let select_chain = MockSelectChain::default();

	// add 42 blocks
	peer.push_blocks(42, false);

	// create an environment with a voting rule that always restricts votes to
	// before the best block by 5 blocks
	let env = test_environment_with_select_chain(
		&link,
		None,
		network_service.clone(),
		sync_service,
		notification_service,
		select_chain.clone(),
		voting_rule::BeforeBestBlockBy(5),
	);

	// both best block and finality target are pointing to the same latest block,
	// therefore we must restrict our vote on top of the given target (#21)
	let hashof21 = client.expect_block_hash_from_id(&BlockId::Number(21)).unwrap();
	select_chain.set_best_chain(client.expect_header(hashof21).unwrap());
	select_chain.set_finality_target(client.expect_header(hashof21).unwrap().hash());

	assert_eq!(
		env.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		16,
	);

	// the returned finality target is already 11 blocks from the best block,
	// therefore there should be no further restriction by the voting rule
	let hashof10 = client.expect_block_hash_from_id(&BlockId::Number(10)).unwrap();
	select_chain.set_best_chain(client.expect_header(hashof21).unwrap());
	select_chain.set_finality_target(client.expect_header(hashof10).unwrap().hash());

	assert_eq!(
		env.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.1,
		10,
	);
}

#[tokio::test]
async fn grandpa_environment_checks_if_best_block_is_descendent_of_finality_target() {
	sp_tracing::try_init_simple();
	use finality_grandpa::voter::Environment;

	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0);
	let network_service = peer.network_service().clone();
	let sync_service = peer.sync_service().clone();
	let notification_service =
		peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
	let link = peer.data.lock().take().unwrap();
	let client = peer.client().as_client().clone();
	let select_chain = MockSelectChain::default();
	let voting_rule = AssertBestBlock::default();
	let env = test_environment_with_select_chain(
		&link,
		None,
		network_service.clone(),
		sync_service.clone(),
		notification_service,
		select_chain.clone(),
		voting_rule.clone(),
	);

	// create a chain that is 10 blocks long
	peer.push_blocks(10, false);

	let hashof5_a = client.expect_block_hash_from_id(&BlockId::Number(5)).unwrap();
	let hashof10_a = client.expect_block_hash_from_id(&BlockId::Number(10)).unwrap();

	// create a fork starting at block 4 that is 6 blocks long
	let fork = peer.generate_blocks_at(
		BlockId::Number(4),
		6,
		BlockOrigin::File,
		|mut builder| {
			builder.push_deposit_log_digest_item(DigestItem::Other(vec![1])).unwrap();
			builder.build().unwrap().block
		},
		false,
		false,
		true,
		ForkChoiceStrategy::LongestChain,
	);

	let hashof5_b = *fork.first().unwrap();
	let hashof10_b = *fork.last().unwrap();

	// returning a finality target that's higher than the best block is inconsistent,
	// therefore the best block should be set to be the same block as the target
	select_chain.set_best_chain(client.expect_header(hashof5_a).unwrap());
	select_chain.set_finality_target(client.expect_header(hashof10_a).unwrap().hash());
	voting_rule.set_expected_best_block(hashof10_a);

	// the voting rule will internally assert that the best block that was passed was `hashof10_a`,
	// instead of the one returned by `SelectChain`
	assert_eq!(
		env.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.0,
		hashof10_a,
	);

	// best block and finality target are blocks at the same height but on different forks,
	// we should override the initial best block (#5B) with the target block (#5A)
	select_chain.set_best_chain(client.expect_header(hashof5_b).unwrap());
	select_chain.set_finality_target(client.expect_header(hashof5_a).unwrap().hash());
	voting_rule.set_expected_best_block(hashof5_a);

	assert_eq!(
		env.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.0,
		hashof5_a,
	);

	// best block is higher than finality target but it's on a different fork,
	// we should override the initial best block (#5A) with the target block (#5B)
	select_chain.set_best_chain(client.expect_header(hashof10_b).unwrap());
	select_chain.set_finality_target(client.expect_header(hashof5_a).unwrap().hash());
	voting_rule.set_expected_best_block(hashof5_a);

	assert_eq!(
		env.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.0,
		hashof5_a,
	);

	// best block is higher than finality target and it's on the same fork,
	// the best block passed to the voting rule should not be overridden
	select_chain.set_best_chain(client.expect_header(hashof10_a).unwrap());
	select_chain.set_finality_target(client.expect_header(hashof5_a).unwrap().hash());
	voting_rule.set_expected_best_block(hashof10_a);

	assert_eq!(
		env.best_chain_containing(peer.client().info().finalized_hash)
			.await
			.unwrap()
			.unwrap()
			.0,
		hashof5_a,
	);
}

// This is a regression test for an issue that was triggered by a reorg
// - https://github.com/paritytech/polkadot-sdk/issues/3487
// - https://github.com/humanode-network/humanode/issues/1104
#[tokio::test]
async fn grandpa_environment_uses_round_base_block_for_voting_if_finality_target_errors() {
	use finality_grandpa::voter::Environment;
	use sp_consensus::SelectChain;

	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0);
	let network_service = peer.network_service().clone();
	let sync_service = peer.sync_service().clone();
	let notification_service =
		peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
	let link = peer.data.lock().take().unwrap();
	let client = peer.client().as_client().clone();
	let select_chain = sc_consensus::LongestChain::new(peer.client().as_backend());

	// create a chain that is 10 blocks long
	peer.push_blocks(10, false);

	let env = test_environment_with_select_chain(
		&link,
		None,
		network_service.clone(),
		sync_service,
		notification_service,
		select_chain.clone(),
		VotingRulesBuilder::default().build(),
	);

	let hashof7 = client.expect_block_hash_from_id(&BlockId::Number(7)).unwrap();
	let hashof8_a = client.expect_block_hash_from_id(&BlockId::Number(8)).unwrap();

	// finalize the 7th block
	peer.client().finalize_block(hashof7, None, false).unwrap();

	assert_eq!(peer.client().info().finalized_hash, hashof7);

	// simulate completed grandpa round
	env.completed(
		1,
		finality_grandpa::round::State {
			prevote_ghost: Some((hashof8_a, 8)),
			finalized: Some((hashof7, 7)),
			estimate: Some((hashof8_a, 8)),
			completable: true,
		},
		Default::default(),
		&finality_grandpa::HistoricalVotes::new(),
	)
	.unwrap();

	// check simulated last completed round
	assert_eq!(
		env.voter_set_state.read().last_completed_round().state,
		finality_grandpa::round::State {
			prevote_ghost: Some((hashof8_a, 8)),
			finalized: Some((hashof7, 7)),
			estimate: Some((hashof8_a, 8)),
			completable: true
		}
	);

	// `hashof8_a` should be finalized next, `best_chain_containing` should return `hashof8_a`
	assert_eq!(env.best_chain_containing(hashof8_a).await.unwrap().unwrap().0, hashof8_a);

	// simulate reorg on block 8 by creating a fork starting at block 7 that is 10 blocks long
	peer.generate_blocks_at(
		BlockId::Number(7),
		10,
		BlockOrigin::File,
		|mut builder| {
			builder.push_deposit_log_digest_item(DigestItem::Other(vec![1])).unwrap();
			builder.build().unwrap().block
		},
		false,
		false,
		true,
		ForkChoiceStrategy::LongestChain,
	);

	// check that new best chain is on longest chain
	assert_eq!(env.select_chain.best_chain().await.unwrap().number, 17);

	// verify that last completed round has `prevote_ghost` and `estimate` blocks related to
	// `hashof8_a`
	assert_eq!(
		env.voter_set_state.read().last_completed_round().state,
		finality_grandpa::round::State {
			prevote_ghost: Some((hashof8_a, 8)),
			finalized: Some((hashof7, 7)),
			estimate: Some((hashof8_a, 8)),
			completable: true
		}
	);

	// `hashof8_a` should be finalized next, `best_chain_containing` should still return `hashof8_a`
	assert_eq!(env.best_chain_containing(hashof8_a).await.unwrap().unwrap().0, hashof8_a);

	// simulate finalization of the `hashof8_a` block
	peer.client().finalize_block(hashof8_a, None, false).unwrap();

	// check that best chain is reorged back
	assert_eq!(env.select_chain.best_chain().await.unwrap().number, 10);
}

#[tokio::test]
async fn grandpa_environment_never_overwrites_round_voter_state() {
	use finality_grandpa::voter::Environment;

	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0);
	let network_service = peer.network_service().clone();
	let sync_service = peer.sync_service().clone();
	let notification_service =
		peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
	let link = peer.data.lock().take().unwrap();

	let keystore = create_keystore(peers[0]);
	let environment = test_environment(
		&link,
		Some(keystore),
		network_service.clone(),
		sync_service,
		notification_service,
		(),
	);

	let round_state = || finality_grandpa::round::State::genesis(Default::default());
	let base = || Default::default();
	let historical_votes = || finality_grandpa::HistoricalVotes::new();

	let get_current_round = |n| {
		let current_rounds = environment
			.voter_set_state
			.read()
			.with_current_round(n)
			.map(|(_, current_rounds)| current_rounds.clone())
			.ok()?;

		Some(current_rounds.get(&n).unwrap().clone())
	};

	// round 2 should not be tracked
	assert_eq!(get_current_round(2), None);

	// after completing round 1 we should start tracking round 2
	environment.completed(1, round_state(), base(), &historical_votes()).unwrap();

	assert_eq!(get_current_round(2).unwrap(), HasVoted::No);

	// we need to call `round_data` for the next round to pick up
	// from the keystore which authority id we'll be using to vote
	environment.round_data(2);

	let info = peer.client().info();

	let prevote =
		finality_grandpa::Prevote { target_hash: info.best_hash, target_number: info.best_number };

	// we prevote for round 2 which should lead to us updating the voter state
	environment.prevoted(2, prevote.clone()).unwrap();

	let has_voted = get_current_round(2).unwrap();

	assert_matches!(has_voted, HasVoted::Yes(_, _));
	assert_eq!(*has_voted.prevote().unwrap(), prevote);

	// if we report round 1 as completed again we should not overwrite the
	// voter state for round 2
	environment.completed(1, round_state(), base(), &historical_votes()).unwrap();

	assert_matches!(get_current_round(2).unwrap(), HasVoted::Yes(_, _));
}

#[tokio::test]
async fn grandpa_environment_removes_concluded_round_voter_state() {
	use finality_grandpa::voter::Environment;

	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);

	let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
	let peer = net.peer(0);
	let network_service = peer.network_service().clone();
	let sync_service = peer.sync_service().clone();
	let notification_service =
		peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
	let link = peer.data.lock().take().unwrap();

	let keystore = create_keystore(peers[0]);
	let environment = test_environment(
		&link,
		Some(keystore),
		network_service,
		sync_service,
		notification_service,
		(),
	);

	let round_state = || finality_grandpa::round::State::genesis(Default::default());
	let base = || Default::default();
	let historical_votes = || finality_grandpa::HistoricalVotes::new();
	let get_current_round = |round| {
		let state = environment.voter_set_state.read();
		let (_, current_rounds) = state.with_current_round(round).ok()?;
		current_rounds.get(&round).cloned()
	};

	// Simulate a catch-up from round 1 to round 5. The skipped round remains
	// live in the background until GRANDPA concludes it.
	environment.round_data(1);
	assert!(environment.voter_set_state.voting_on(1).is_some());
	let info = peer.client().info();
	environment
		.proposed(
			1,
			PrimaryPropose::<<Block as BlockT>::Header> {
				target_hash: info.best_hash,
				target_number: info.best_number,
			},
		)
		.unwrap();
	environment.completed(5, round_state(), base(), &historical_votes()).unwrap();
	assert_matches!(get_current_round(1), Some(HasVoted::Yes(_, _)));
	assert_eq!(get_current_round(6), Some(HasVoted::No));

	// Concluding the skipped round must clean up only that round. The new best
	// round and its voter state must remain tracked.
	environment.concluded(1, round_state(), base(), &historical_votes()).unwrap();
	assert_eq!(get_current_round(1), None);
	assert_eq!(get_current_round(6), Some(HasVoted::No));
	assert!(environment.voter_set_state.voting_on(1).is_none());
}

#[tokio::test]
async fn justification_with_equivocation() {
	use sp_application_crypto::Pair;

	// we have 100 authorities
	let pairs = (0..100).map(|n| AuthorityPair::from_seed(&[n; 32])).collect::<Vec<_>>();
	let voters = pairs
		.iter()
		.map(AuthorityPair::public)
		.map(|id| (id.into(), 1))
		.collect::<Vec<_>>();
	let api = TestApi::new(voters.clone());
	let mut net = GrandpaTestNet::new(api.clone(), 1, 0);

	// we create a basic chain with 3 blocks (no forks)
	net.peer(0).push_blocks(3, false);

	let client = net.peer(0).client().as_client().clone();
	let hashof1 = client.expect_block_hash_from_id(&BlockId::Number(1)).unwrap();
	let hashof2 = client.expect_block_hash_from_id(&BlockId::Number(2)).unwrap();
	let hashof3 = client.expect_block_hash_from_id(&BlockId::Number(3)).unwrap();
	let block1 = client.expect_header(hashof1).unwrap();
	let block2 = client.expect_header(hashof2).unwrap();
	let block3 = client.expect_header(hashof3).unwrap();

	let set_id = 0;
	let justification = {
		let round = 1;

		let make_precommit = |target_hash, target_number, pair: &AuthorityPair| {
			let precommit = finality_grandpa::Precommit { target_hash, target_number };

			let msg = finality_grandpa::Message::Precommit(precommit.clone());
			let encoded = sp_consensus_grandpa::localized_payload(round, set_id, &msg);

			let precommit = finality_grandpa::SignedPrecommit {
				precommit: precommit.clone(),
				signature: pair.sign(&encoded[..]).into(),
				id: pair.public().into(),
			};

			precommit
		};

		let mut precommits = Vec::new();

		// we have 66/100 votes for block #3 and therefore do not have threshold to finalize
		for pair in pairs.iter().take(66) {
			let precommit = make_precommit(block3.hash(), *block3.number(), pair);
			precommits.push(precommit);
		}

		// we create an equivocation for the 67th validator targeting blocks #1 and #2.
		// this should be accounted as "voting for all blocks" and therefore block #3 will
		// have 67/100 votes, reaching finality threshold.
		{
			precommits.push(make_precommit(block1.hash(), *block1.number(), &pairs[66]));
			precommits.push(make_precommit(block2.hash(), *block2.number(), &pairs[66]));
		}

		let commit = finality_grandpa::Commit {
			target_hash: block3.hash(),
			target_number: *block3.number(),
			precommits,
		};

		GrandpaJustification::from_commit(&client, round, commit).unwrap()
	};

	// the justification should include the minimal necessary vote ancestry and
	// the commit should be valid
	assert!(justification.verify(set_id, &voters).is_ok());
}

#[tokio::test]
async fn imports_justification_for_regular_blocks_on_import() {
	// NOTE: this is a regression test since initially we would only import
	// justifications for authority change blocks, and would discard any
	// existing justification otherwise.
	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api.clone(), 1, 0);

	let client = net.peer(0).client().clone();
	let (block_import, ..) = net.make_block_import(client.clone());
	let full_client = client.as_client();

	// create a new block (without importing it)
	let generate_block = |parent| {
		let builder = BlockBuilderBuilder::new(&*full_client)
			.on_parent_block(parent)
			.fetch_parent_block_number(&*full_client)
			.unwrap()
			.build()
			.unwrap();
		builder.build().unwrap().block
	};

	// create a valid justification, with one precommit targeting the block
	let make_justification = |round, hash, number| {
		let set_id = 0;

		let precommit = finality_grandpa::Precommit { target_hash: hash, target_number: number };

		let msg = finality_grandpa::Message::Precommit(precommit.clone());
		let encoded = sp_consensus_grandpa::localized_payload(round, set_id, &msg);
		let signature = peers[0].sign(&encoded[..]).into();

		let precommit = finality_grandpa::SignedPrecommit {
			precommit,
			signature,
			id: peers[0].public().into(),
		};

		let commit = finality_grandpa::Commit {
			target_hash: hash,
			target_number: number,
			precommits: vec![precommit],
		};

		GrandpaJustification::from_commit(&full_client, round, commit).unwrap()
	};

	let generate_and_import_block_with_justification = |parent| {
		// we import the block with justification attached
		let block = generate_block(parent);
		let block_hash = block.hash();
		let justification = make_justification(1, block_hash, *block.header.number());

		let mut import = BlockImportParams::new(BlockOrigin::File, block.header);
		import.justifications = Some((GRANDPA_ENGINE_ID, justification.encode()).into());
		import.body = Some(block.extrinsics);
		import.fork_choice = Some(ForkChoiceStrategy::LongestChain);

		assert_eq!(
			// NOTE: we use `block_on` here because async closures are
			// unsupported and it doesn't matter if we block in a test
			futures::executor::block_on(block_import.import_block(import)).unwrap(),
			ImportResult::Imported(ImportedAux {
				needs_justification: false,
				clear_justification_requests: false,
				bad_justification: false,
				is_new_best: true,
				..Default::default()
			}),
		);

		block_hash
	};

	let block1 =
		generate_and_import_block_with_justification(full_client.chain_info().genesis_hash);

	// the justification should be imported and available from the client
	assert!(client.justifications(block1).unwrap().is_some());

	// subsequent justifications should be ignored and not imported
	let mut parent = block1;
	for _ in 2..JUSTIFICATION_IMPORT_PERIOD {
		parent = generate_and_import_block_with_justification(parent);
		assert!(client.justifications(parent).unwrap().is_none());
	}

	let block32 = generate_and_import_block_with_justification(parent);

	// until we reach a block in the next justification import period, at
	// which point we should import it
	assert!(client.justifications(block32).unwrap().is_some());
}

#[tokio::test]
async fn grandpa_environment_doesnt_send_equivocation_reports_for_itself() {
	use finality_grandpa::voter::Environment;

	let alice = Ed25519Keyring::Alice;
	let voters = make_ids(&[alice]);

	let environment = {
		let mut net = GrandpaTestNet::new(TestApi::new(voters), 1, 0);
		let peer = net.peer(0);
		let network_service = peer.network_service().clone();
		let sync_service = peer.sync_service().clone();
		let notification_service =
			peer.take_notification_service(&grandpa_protocol_name::NAME.into()).unwrap();
		let link = peer.data.lock().take().unwrap();
		let keystore = create_keystore(alice);
		test_environment(
			&link,
			Some(keystore),
			network_service.clone(),
			sync_service,
			notification_service,
			(),
		)
	};

	let signed_prevote = {
		let prevote = finality_grandpa::Prevote { target_hash: H256::random(), target_number: 1 };

		let signed = alice.sign(&[]).into();
		(prevote, signed)
	};

	let mut equivocation = finality_grandpa::Equivocation {
		round_number: 1,
		identity: alice.public().into(),
		first: signed_prevote.clone(),
		second: signed_prevote.clone(),
	};

	// we need to call `round_data` to pick up from the keystore which
	// authority id we'll be using to vote
	environment.round_data(1);

	// reporting the equivocation should fail since the offender is a local
	// authority (i.e. we have keys in our keystore for the given id)
	let equivocation_proof = sp_consensus_grandpa::Equivocation::Prevote(equivocation.clone());
	assert!(matches!(environment.report_equivocation(equivocation_proof), Err(Error::Safety(_))));

	// if we set the equivocation offender to another id for which we don't have
	// keys it should work
	equivocation.identity = AuthorityId::from([1; 32]);
	let equivocation_proof = sp_consensus_grandpa::Equivocation::Prevote(equivocation);
	environment.report_equivocation(equivocation_proof).unwrap();
}

#[tokio::test]
async fn revert_prunes_authority_changes() {
	sp_tracing::try_init_simple();

	let peers = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];

	type TestBlockBuilder<'a> = BlockBuilder<'a, Block, PeersFullClient>;
	let edit_block = |mut builder: TestBlockBuilder| {
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: make_ids(peers), delay: 0 },
		);
		builder.build().unwrap().block
	};

	let api = TestApi::new(make_ids(peers));

	let mut net = GrandpaTestNet::new(api, 3, 0);
	tokio::spawn(initialize_grandpa(&mut net, peers));

	let peer = net.peer(0);
	let client = peer.client().as_client();

	// Test scenario: (X) = auth-change, 24 = revert-point
	//
	//              +---------(27)
	//             /
	// 0---(21)---23---24---25---(28)---30
	//                  ^    \
	//        revert-point    +------(29)

	// Construct canonical chain

	// add 20 blocks
	peer.push_blocks(20, false);
	// at block 21 we add an authority transition
	peer.generate_blocks(1, BlockOrigin::File, edit_block);
	// add more blocks on top of it (until we have 24)
	peer.push_blocks(3, false);
	// add more blocks on top of it (until we have 27)
	peer.push_blocks(3, false);
	// at block 28 we add an authority transition
	peer.generate_blocks(1, BlockOrigin::File, edit_block);
	// add more blocks on top of it (until we have 30)
	peer.push_blocks(2, false);

	// Fork before revert point

	// add more blocks on top of block 23 (until we have 26)
	let hash = peer
		.generate_blocks_at(
			BlockId::Number(23),
			3,
			BlockOrigin::File,
			|mut builder| {
				builder.push_deposit_log_digest_item(DigestItem::Other(vec![1])).unwrap();
				builder.build().unwrap().block
			},
			false,
			false,
			true,
			ForkChoiceStrategy::LongestChain,
		)
		.pop()
		.unwrap();
	// at block 27 of the fork add an authority transition
	peer.generate_blocks_at(
		BlockId::Hash(hash),
		1,
		BlockOrigin::File,
		edit_block,
		false,
		false,
		true,
		ForkChoiceStrategy::LongestChain,
	);

	// Fork after revert point

	// add more block on top of block 25 (until we have 28)
	let hash = peer
		.generate_blocks_at(
			BlockId::Number(25),
			3,
			BlockOrigin::File,
			|mut builder| {
				builder.push_deposit_log_digest_item(DigestItem::Other(vec![2])).unwrap();
				builder.build().unwrap().block
			},
			false,
			false,
			true,
			ForkChoiceStrategy::LongestChain,
		)
		.pop()
		.unwrap();
	// at block 29 of the fork add an authority transition
	peer.generate_blocks_at(
		BlockId::Hash(hash),
		1,
		BlockOrigin::File,
		edit_block,
		false,
		false,
		true,
		ForkChoiceStrategy::LongestChain,
	);

	revert(client.clone(), 6).unwrap();

	let persistent_data: PersistentData<Block> = aux_schema::load_persistent(
		&*client,
		client.info().genesis_hash,
		Zero::zero(),
		|| unreachable!(),
	)
	.unwrap();
	let changes_num: Vec<_> = persistent_data
		.authority_set
		.inner()
		.pending_standard_changes
		.iter()
		.map(|(_, n, _)| *n)
		.collect();
	assert_eq!(changes_num, [21, 27]);
}

#[tokio::test]
async fn observer_finalizes_through_authority_set_change() {
	sp_tracing::try_init_simple();
	let peers_a = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];
	let peers_b = &[Ed25519Keyring::Alice, Ed25519Keyring::Bob, Ed25519Keyring::Charlie];

	let mut net = GrandpaTestNet::new(TestApi::new(make_ids(peers_a)), 3, 0);
	let voters = initialize_grandpa(&mut net, peers_a);

	// Add observer peer without justification import so it can only finalize
	// via gossiped commit messages, not via justification sync.
	net.add_full_peer_with_config(FullPeerConfig {
		notifications_protocols: vec![grandpa_protocol_name::NAME.into()],
		disable_justification_import: true,
		..Default::default()
	});

	// Set up peer #3 as a light observer (no keystore, cannot vote).
	let notification_service = net.peers[3]
		.take_notification_service(&grandpa_protocol_name::NAME.into())
		.unwrap();
	let observer = observer::run_grandpa_observer(
		Config {
			gossip_duration: TEST_GOSSIP_DURATION,
			justification_generation_period: 32,
			keystore: None,
			name: Some("observer".to_string()),
			local_role: Role::Full,
			observer_enabled: true,
			telemetry: None,
			protocol_name: grandpa_protocol_name::NAME.into(),
		},
		net.peers[3].data.lock().take().expect("link initialized at startup; qed"),
		net.peers[3].network_service().clone(),
		net.peers[3].sync_service().clone(),
		notification_service,
	)
	.unwrap();

	// Push blocks 1-14.
	net.peer(0).push_blocks(14, false);
	// Block 15: schedule authority set change with delay=4 (enacted at block 20).
	net.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: make_ids(peers_b), delay: 4 },
		);
		builder.build().unwrap().block
	});
	// Push blocks 16-30.
	net.peer(0).push_blocks(15, false);
	net.run_until_sync().await;

	for i in 0..4 {
		assert_eq!(net.peer(i).client().info().best_number, 30, "Peer #{} failed to sync", i);
	}

	let net = Arc::new(Mutex::new(net));

	tokio::spawn(voters);
	tokio::spawn(observer);

	// Wait for all 4 peers (including the observer) to finalize block 30.
	// If the commit for the authority-change block is not gossiped, the observer will
	// get stuck and this will time out.
	let mut finality_notifications = Vec::new();
	for peer_id in 0..4 {
		let client = net.lock().peers[peer_id].client().clone();
		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &30))
				.for_each(move |_| future::ready(())),
		);
	}
	let wait_for = futures::future::join_all(finality_notifications);
	run_until_complete(wait_for, &net).await;
}

#[tokio::test]
async fn startup_requests_justifications_above_best_block() {
	for delay in [0, 1] {
		let mut net = GrandpaTestNet::new(TestApi::new(make_ids(&[Ed25519Keyring::Alice])), 2, 0);
		net.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
			add_scheduled_change(
				&mut builder,
				ScheduledChange { next_authorities: make_ids(&[Ed25519Keyring::Bob]), delay },
			);
			builder.build().expect("scheduled change block builds").block
		});
		net.peer(0).push_blocks(delay as usize, false);

		let source = net.peer(0).client().as_client();
		let client = net.peer(1).client().clone();
		let full_client = client.as_client();
		let (block_import, ..) = net.make_block_import(client.clone());
		for number in 1..=delay + 1 {
			let hash = source
				.expect_block_hash_from_id(&BlockId::Number(number))
				.expect("source block exists");
			let header = source
				.header(hash)
				.expect("header lookup succeeds")
				.expect("source header exists");
			let mut import = BlockImportParams::new(BlockOrigin::NetworkInitialSync, header);
			import.state_action = sc_consensus::StateAction::Skip;
			import.fork_choice = Some(ForkChoiceStrategy::Custom(false));
			assert_matches!(
				block_import.import_block(import).await.expect("header import succeeds"),
				ImportResult::Imported(_)
			);

			if number < delay + 1 {
				let (_, justification_import, _) = net.make_block_import(client.clone());
				assert!(justification_import
					.expect("GRANDPA imports justifications")
					.on_start()
					.await
					.is_empty());
			}
		}
		assert_eq!(full_client.chain_info().best_number, 0);

		// Rebuild GRANDPA from persisted changes, as a restarted import queue does.
		let (_, justification_import, link) = net.make_block_import(client.clone());
		let mut justification_import =
			justification_import.expect("GRANDPA imports justifications");
		let link = link.lock().take().expect("GRANDPA link initialized");
		let number = delay + 1;
		let hash = source
			.expect_block_hash_from_id(&BlockId::Number(number))
			.expect("source block exists");
		assert_eq!(
			justification_import.on_start().await,
			vec![(hash, number)],
			"stored effective block needs a justification with delay {delay}",
		);

		let precommit = finality_grandpa::Precommit { target_hash: hash, target_number: number };
		let message = finality_grandpa::Message::Precommit(precommit.clone());
		let payload = sp_consensus_grandpa::localized_payload(1, 0, &message);
		let commit = finality_grandpa::Commit {
			target_hash: hash,
			target_number: number,
			precommits: vec![finality_grandpa::SignedPrecommit {
				precommit,
				signature: Ed25519Keyring::Alice.sign(&payload).into(),
				id: Ed25519Keyring::Alice.public().into(),
			}],
		};
		let proof =
			GrandpaJustification::from_commit(&full_client, 1, commit).expect("valid commit");
		justification_import
			.import_justification(hash, number, (GRANDPA_ENGINE_ID, proof.encode()))
			.await
			.expect("signed justification finalizes the effective block");
		assert_eq!(full_client.chain_info().finalized_number, number);
		assert_eq!(link.shared_authority_set().set_id(), 1);
		assert!(justification_import.on_start().await.is_empty());
	}
}

#[tokio::test]
async fn concurrent_finalization_of_change_block_doesnt_panic() {
	// Regression test for a panic in `GrandpaBlockImport::import_justification`:
	//
	//     'returns Ok when no authority set change should be enacted; qed;'
	//
	// When importing a block that enacts a standard authority set change,
	// `import_justification` verifies the block's justification against the current
	// set id and then calls `environment::finalize_block` to enact the change. If
	// another finalizer (the GRANDPA voter acting on a gossiped commit, or a
	// justification imported via sync) finalizes the *same* block in the window
	// between the verification and `finalize_block` acquiring the authority set lock,
	// then `finalize_block` short-circuits on its "already finalized in the canonical
	// chain" guard and returns `Ok(())` — while `import_justification` was told the
	// block enacts a change (`enacts_change == true`), tripping the assertion.
	//
	// The fix decodes the justification without holding the authority-set lock and
	// verifies it under the lock used for finalization. This test drives two
	// drives two justification importers at the same change block concurrently. It
	// does not force the exact historical interleaving, but it checks the intended
	// stable outcome: one importer enacts the change, while the importer that lost
	// the race observes its old-set justification as stale instead of panicking or
	// finalizing the change twice.
	let peers = &[Ed25519Keyring::Alice];
	let voters = make_ids(peers);
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api.clone(), 1, 0);

	let client = net.peer(0).client().clone();
	let full_client = client.as_client();
	let backend = client.as_backend();

	// build a raw `GrandpaBlockImport` so we can drive `import_justification`
	// (with `enacts_change = true`) directly, mirroring the internal `import_block`
	// path that hits the assertion.
	let (block_import, link) = block_import(
		full_client.clone(),
		JUSTIFICATION_IMPORT_PERIOD,
		&api,
		LongestChain::new(backend.clone()),
		None,
		None,
	)
	.unwrap();

	// build block #1 scheduling an immediate (delay 0) authority set change.
	let mut builder = BlockBuilderBuilder::new(&*full_client)
		.on_parent_block(full_client.chain_info().best_hash)
		.fetch_parent_block_number(&*full_client)
		.unwrap()
		.build()
		.unwrap();
	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: make_ids(peers), delay: 0 },
	);
	let block = builder.build().unwrap().block;
	let hash = block.hash();
	let number = *block.header.number();

	// import the change block *without* a justification: this registers the pending
	// standard change in the shared authority set (set id stays 0). `import_block`
	// reports `needs_justification == true` for it.
	let mut import = BlockImportParams::new(BlockOrigin::File, block.header);
	import.body = Some(block.extrinsics);
	import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	assert_matches!(
		block_import.import_block(import).await.unwrap(),
		ImportResult::Imported(ImportedAux { needs_justification: true, .. })
	);

	// a valid justification for the change block, signed by the current (set 0)
	// authorities — exactly what a finalizer verifies before calling `finalize_block`.
	let justification = {
		let set_id = 0;
		let round = 1;
		let precommit = finality_grandpa::Precommit { target_hash: hash, target_number: number };
		let msg = finality_grandpa::Message::Precommit(precommit.clone());
		let encoded = sp_consensus_grandpa::localized_payload(round, set_id, &msg);
		let signature = peers[0].sign(&encoded[..]).into();
		let precommit = finality_grandpa::SignedPrecommit {
			precommit,
			signature,
			id: peers[0].public().into(),
		};
		let commit = finality_grandpa::Commit {
			target_hash: hash,
			target_number: number,
			precommits: vec![precommit],
		};
		GrandpaJustification::from_commit(&full_client, round, commit).unwrap()
	};
	let justification = justification.encode();

	// Drive two justification importers at the same change block concurrently:
	//  - one with `enacts_change = false`, standing in for a sync justification import that
	//    finalizes the block and enacts the change;
	//  - one with `enacts_change = true`, standing in for the block-import path that expects to
	//    enact the change and which carries the assertion.
	// Both go through `finalize_block` against the same shared authority set. The
	// `enacts_change = true` path must not be able to verify against set 0, get
	// overtaken, and then trip the assertion.
	let barrier = std::sync::Arc::new(std::sync::Barrier::new(2));

	let other_finalizer = {
		let block_import = block_import.clone();
		let justification = justification.clone();
		let barrier = barrier.clone();
		std::thread::spawn(move || {
			barrier.wait();
			block_import.import_justification(
				hash,
				number,
				(GRANDPA_ENGINE_ID, justification),
				false,
				false,
			)
		})
	};

	barrier.wait();
	let import_result = block_import.import_justification(
		hash,
		number,
		(GRANDPA_ENGINE_ID, justification),
		true,
		false,
	);

	// `join().unwrap()` would surface a panic on the other thread; the assertion would
	// surface a panic on this one. Neither must happen.
	let other_result = other_finalizer.join().unwrap();

	// exactly one finalizer enacts the change; the one that was overtaken sees the
	// already-advanced set id and rejects its now-stale justification.
	let outcomes = [import_result, other_result];
	assert_eq!(outcomes.iter().filter(|r| r.is_ok()).count(), 1, "exactly one finalizer enacts");
	assert!(
		outcomes.iter().any(|r| matches!(r, Err(ConsensusError::OutdatedJustification))),
		"the overtaken finalizer rejects its stale justification",
	);

	// the authority set change was enacted exactly once and the block is finalized.
	assert_eq!(link.shared_authority_set().set_id(), 1);
	assert_eq!(full_client.info().finalized_number, number);
}

#[test]
fn find_legacy_change_forced_takes_precedence_over_scheduled() {
	let mut scheduled = vec![1u8]; // ScheduledChange
	scheduled.extend(codec::Compact(1u32).encode());
	scheduled.extend([0x42u8; 32]);
	scheduled.extend(1u64.encode());
	scheduled.extend(0u64.encode()); // delay

	let mut forced = vec![2u8]; // ForcedChange
	forced.extend(12u64.encode()); // median_last_finalized
	forced.extend(codec::Compact(1u32).encode());
	forced.extend([0x82u8; 32]);
	forced.extend(5u64.encode());
	forced.extend(3u64.encode()); // delay

	let header = substrate_test_runtime_client::runtime::Header::new(
		20,
		Default::default(),
		Default::default(),
		Default::default(),
		sp_runtime::Digest {
			logs: vec![
				DigestItem::Consensus(GRANDPA_ENGINE_ID, scheduled),
				DigestItem::Consensus(GRANDPA_ENGINE_ID, forced),
			],
		},
	);

	// Forced lookup must skip the earlier ScheduledChange and return the ForcedChange (#103).
	let (median, change) = import::find_legacy_change::<BlockNumber>(&header, true)
		.expect("forced change must be found even after scheduled change");
	assert_eq!(median, Some(12));
	assert_eq!(change.delay, 3);
	assert_eq!(change.next_authorities, vec![(AuthorityId::Legacy([0x82; 32]), 5)]);

	// Normal scheduled lookup returns the ScheduledChange.
	let (median, change) =
		import::find_legacy_change::<BlockNumber>(&header, false).expect("scheduled change");
	assert_eq!(median, None);
	assert_eq!(change.delay, 0);
	assert_eq!(change.next_authorities, vec![(AuthorityId::Legacy([0x42; 32]), 1)]);
}

#[tokio::test]
async fn invalid_justification_does_not_clobber_pq_activation() {
	let voters = make_ids(&[Ed25519Keyring::Alice]);
	let api = TestApi::new(voters);
	let mut net = GrandpaTestNet::new(api, 1, 0);
	let client = net.peer(0).client().clone();
	let (block_import, just_import, link) = net.make_block_import(client.clone());
	let link = link.lock().take().unwrap();
	let authority_set = link.shared_authority_set().clone();

	// Push one block so its header exists in client DB.
	let full_client = client.as_client();
	let builder = BlockBuilderBuilder::new(&*full_client)
		.on_parent_block(full_client.chain_info().best_hash)
		.fetch_parent_block_number(&*full_client)
		.unwrap()
		.build()
		.unwrap();
	let block = builder.build().unwrap().block;
	let hash = block.header.hash();
	let mut import = BlockImportParams::new(BlockOrigin::File, block.header);
	import.body = Some(block.extrinsics);
	import.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	block_import.import_block(import).await.unwrap();

	// Simulate PQ already active on the shared authority set.
	let active = crate::authorities::PqGrandpaActivation::Legacy(Some(1));
	authority_set.set_pq_grandpa_from_set_id(active);

	// Feeding an invalid justification for block #1 (whose parent runtime reports None) must NOT
	// overwrite the live PQ activation (#60).
	let mut just_import = just_import.unwrap();
	assert!(just_import
		.import_justification(hash, 1, (GRANDPA_ENGINE_ID, vec![0xde, 0xad]))
		.await
		.is_err());
	assert_eq!(authority_set.pq_grandpa_from_set_id(), active);
}

#[tokio::test]
async fn legacy_to_pq_and_slh_handoff_between_independent_nodes() {
	use subtensor_pq_consensus::{
		derive_seed, ConsensusSchemeId, PqAuthorityId, PqConsensusScheme, SlhDsaShake128s,
		GRANDPA_CONTEXT, PQ_CRYPTO_ID,
	};

	struct DualPqKeystore {
		ed_inner: sp_keystore::testing::MemoryKeystore,
		pq_keys: Vec<(PqAuthorityId, ConsensusSchemeId, Vec<u8>)>,
	}
	impl sp_keystore::Keystore for DualPqKeystore {
		fn sign_with(
			&self,
			id: sp_core::crypto::KeyTypeId,
			crypto_id: sp_core::crypto::CryptoTypeId,
			public: &[u8],
			msg: &[u8],
		) -> Result<Option<Vec<u8>>, sp_keystore::Error> {
			if id == sp_application_crypto::key_types::GRANDPA && crypto_id == PQ_CRYPTO_ID {
				for (pk, scheme, seed) in &self.pq_keys {
					if pk.to_raw_vec() == public {
						return Ok(scheme.sign(seed, msg, GRANDPA_CONTEXT, None));
					}
				}
				return Ok(None);
			}
			self.ed_inner.sign_with(id, crypto_id, public, msg)
		}
		fn sr25519_public_keys(
			&self,
			id: sp_core::crypto::KeyTypeId,
		) -> Vec<sp_core::sr25519::Public> {
			self.ed_inner.sr25519_public_keys(id)
		}
		fn sr25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::sr25519::Public, sp_keystore::Error> {
			self.ed_inner.sr25519_generate_new(id, seed)
		}
		fn sr25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::sr25519::Signature>, sp_keystore::Error> {
			self.ed_inner.sr25519_sign(id, public, msg)
		}
		fn sr25519_vrf_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			data: &sp_core::sr25519::vrf::VrfSignData,
		) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, sp_keystore::Error> {
			self.ed_inner.sr25519_vrf_sign(id, public, data)
		}
		fn sr25519_vrf_pre_output(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			input: &sp_core::sr25519::vrf::VrfInput,
		) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, sp_keystore::Error> {
			self.ed_inner.sr25519_vrf_pre_output(id, public, input)
		}
		fn ed25519_public_keys(
			&self,
			id: sp_core::crypto::KeyTypeId,
		) -> Vec<sp_core::ed25519::Public> {
			self.ed_inner.ed25519_public_keys(id)
		}
		fn ed25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ed25519::Public, sp_keystore::Error> {
			self.ed_inner.ed25519_generate_new(id, seed)
		}
		fn ed25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ed25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ed25519::Signature>, sp_keystore::Error> {
			self.ed_inner.ed25519_sign(id, public, msg)
		}
		fn ecdsa_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
			self.ed_inner.ecdsa_public_keys(id)
		}
		fn ecdsa_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ecdsa::Public, sp_keystore::Error> {
			self.ed_inner.ecdsa_generate_new(id, seed)
		}
		fn ecdsa_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.ed_inner.ecdsa_sign(id, public, msg)
		}
		fn ecdsa_sign_prehashed(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8; 32],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.ed_inner.ecdsa_sign_prehashed(id, public, msg)
		}
		fn insert(
			&self,
			id: sp_core::crypto::KeyTypeId,
			suri: &str,
			public: &[u8],
		) -> Result<(), ()> {
			self.ed_inner.insert(id, suri, public)
		}
		fn keys(&self, id: sp_core::crypto::KeyTypeId) -> Result<Vec<Vec<u8>>, sp_keystore::Error> {
			self.ed_inner.keys(id)
		}
		fn has_keys(&self, public_keys: &[(Vec<u8>, sp_core::crypto::KeyTypeId)]) -> bool {
			public_keys.iter().all(|(pub_bytes, id)| {
				if *id == sp_application_crypto::key_types::GRANDPA &&
					self.pq_keys.iter().any(|(pk, _, _)| pk.to_raw_vec() == *pub_bytes)
				{
					return true;
				}
				self.ed_inner.has_keys(&[(pub_bytes.clone(), *id)])
			})
		}
	}

	let legacy_peers = [Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let ml_seeds = [[31u8; 32], [32u8; 32]];
	let ml_ids: Vec<PqAuthorityId> = ml_seeds
		.iter()
		.map(|seed| {
			PqAuthorityId::new(
				ConsensusSchemeId::MlDsa44,
				ConsensusSchemeId::MlDsa44.public_from_seed(seed).unwrap(),
			)
			.unwrap()
		})
		.collect();
	let slh_seeds = [derive_seed(&[41u8; 32]), derive_seed(&[42u8; 32])];
	let slh_ids: Vec<PqAuthorityId> = slh_seeds
		.iter()
		.map(|seed| {
			PqAuthorityId::new(
				ConsensusSchemeId::SlhDsaShake128s,
				SlhDsaShake128s::public_from_seed(seed).unwrap(),
			)
			.unwrap()
		})
		.collect();

	let api = TestApi::new(make_ids(&legacy_peers)).with_pq_grandpa_from_set_id(Some(1));
	let net = Arc::new(Mutex::new(GrandpaTestNet::new(api, 2, 0)));

	let mut voters = Vec::new();
	for idx in 0..2 {
		let ed_inner = sp_keystore::testing::MemoryKeystore::new();
		ed_inner
			.ed25519_generate_new(
				sp_application_crypto::key_types::GRANDPA,
				Some(&legacy_peers[idx].to_seed()),
			)
			.unwrap();
		let ks: KeystorePtr = Arc::new(DualPqKeystore {
			ed_inner,
			pq_keys: vec![
				(ml_ids[idx].clone(), ConsensusSchemeId::MlDsa44, ml_seeds[idx].to_vec()),
				(slh_ids[idx].clone(), ConsensusSchemeId::SlhDsaShake128s, slh_seeds[idx].to_vec()),
			],
		});
		let (net_service, link, sync, notification_service) = {
			let mut net = net.lock();
			let link = net.peers[idx].data.lock().take().expect("link initialized");
			(
				net.peers[idx].network_service().clone(),
				link,
				net.peers[idx].sync_service().clone(),
				net.peers[idx]
					.take_notification_service(&grandpa_protocol_name::NAME.into())
					.unwrap(),
			)
		};
		let params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 1,
				keystore: Some(ks),
				name: Some(format!("pq-peer#{idx}")),
				local_role: Role::Authority,
				observer_enabled: false,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};
		voters.push(run_grandpa_voter(params).expect("voter starts"));
	}

	// Block 1: Legacy -> ML-DSA-44 handoff (set 0 -> set 1).
	let ml_set: AuthorityList = ml_ids.iter().cloned().map(|id| (id, 1)).collect();
	let slh_set: AuthorityList = slh_ids.iter().cloned().map(|id| (id, 1)).collect();
	{
		let ml_set_for_block = ml_set.clone();
		net.lock().peer(0).generate_blocks(1, BlockOrigin::File, move |mut builder| {
			builder
				.push_storage_change(b":pq_grandpa_from_set_id".to_vec(), Some(1u64.encode()))
				.unwrap();
			add_scheduled_change(
				&mut builder,
				ScheduledChange { next_authorities: ml_set_for_block.clone(), delay: 0 },
			);
			builder.build().unwrap().block
		});
	}
	net.lock().run_until_sync().await;

	{
		let net_for_prod = net.clone();
		let client = net.lock().peers[0].client().clone();
		let slh_set_for_block = slh_set.clone();
		let block_production = client
			.finality_notification_stream()
			.take_while(|n| future::ready(n.header.number() < &4))
			.for_each(move |n| {
				match n.header.number() {
					1 => {
						// Block 2: finalized by ML-DSA-44 set 1.
						net_for_prod.lock().peer(0).push_blocks(1, false);
					},
					2 => {
						// Block 3: ML-DSA-44 -> SLH-DSA-SHAKE-128s handoff (set 1 -> set 2).
						let slh_set = slh_set_for_block.clone();
						net_for_prod.lock().peer(0).generate_blocks(
							1,
							BlockOrigin::File,
							move |mut builder| {
								add_scheduled_change(
									&mut builder,
									ScheduledChange { next_authorities: slh_set.clone(), delay: 0 },
								);
								builder.build().unwrap().block
							},
						);
					},
					3 => {
						// Block 4: finalized by SLH-DSA-SHAKE-128s set 2 (#1, #8).
						net_for_prod.lock().peer(0).push_blocks(1, false);
					},
					_ => {},
				}
				future::ready(())
			});
		tokio::spawn(block_production);
	}

	for voter in voters {
		tokio::spawn(voter);
	}

	let mut finality_notifications = Vec::new();
	for idx in 0..2 {
		let client = net.lock().peers[idx].client().clone();
		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &4))
				.for_each(|_| future::ready(())),
		);
	}
	run_until_complete(future::join_all(finality_notifications), &net).await;

	for idx in 0..2 {
		let client = net.lock().peer(idx).client().as_client();
		assert_eq!(client.chain_info().finalized_number, 4);
		let set: AuthoritySet<Hash, BlockNumber> =
			aux_schema::load_authorities(&*client).expect("authority set persisted");
		assert_eq!(set.set_id, 2);
		assert_eq!(set.current_authorities, slh_set);
	}
}

// Runtime-first GRANDPA rollout must preserve v498 32-byte digest compatibility before PQ
// activation while rejecting legacy digests once PQ GRANDPA is active.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[tokio::test]
async fn runtime_first_classical_digest_imports_pre_pq_and_rejects_post_pq() {
	use codec::DecodeAll;

	let genesis_authorities = make_ids(&[Ed25519Keyring::Alice, Ed25519Keyring::Bob]);
	let next_classical = make_ids(&[Ed25519Keyring::Charlie, Ed25519Keyring::Dave]);
	let legacy_digest = sp_consensus_grandpa::ConsensusLog::<BlockNumber>::ScheduledChange(
		ScheduledChange { next_authorities: next_classical.clone(), delay: 0 },
	)
	.encode_for_digest();
	let legacy_forced_digest = sp_consensus_grandpa::ConsensusLog::<BlockNumber>::ForcedChange(
		0,
		ScheduledChange { next_authorities: next_classical.clone(), delay: 0 },
	)
	.encode_for_digest();
	// Confirm digests are in exact v498 32-byte layout (smaller than canonical 33-byte layout).
	assert!(
		sp_consensus_grandpa::ConsensusLog::<BlockNumber>::decode_all(&mut &legacy_digest[..])
			.is_err()
	);
	assert!(sp_consensus_grandpa::ConsensusLog::<BlockNumber>::decode_all(
		&mut &legacy_forced_digest[..]
	)
	.is_err());

	// 1. Pre-PQ ScheduledChange in v498 layout is recognized by 501 GrandpaBlockImport.
	let mut net_pre = GrandpaTestNet::new(TestApi::new(genesis_authorities.clone()), 1, 0);
	net_pre.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		builder
			.push_deposit_log_digest_item(DigestItem::Consensus(
				GRANDPA_ENGINE_ID,
				legacy_digest.clone(),
			))
			.unwrap();
		builder.build().unwrap().block
	});
	let set_pre: AuthoritySet<Hash, BlockNumber> =
		aux_schema::load_authorities(&*net_pre.peer(0).client().as_client())
			.expect("authority set persisted");
	let pending_pre: Vec<_> = set_pre.pending_changes().collect();
	assert_eq!(pending_pre.len(), 1);
	assert_eq!(pending_pre[0].next_authorities, next_classical);

	// 2. Pre-PQ ForcedChange in v498 layout is enacted on import by 501 GrandpaBlockImport.
	let mut net_forced = GrandpaTestNet::new(TestApi::new(genesis_authorities.clone()), 1, 0);
	net_forced.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		builder
			.push_deposit_log_digest_item(DigestItem::Consensus(
				GRANDPA_ENGINE_ID,
				legacy_forced_digest.clone(),
			))
			.unwrap();
		builder.build().unwrap().block
	});
	let set_forced: AuthoritySet<Hash, BlockNumber> =
		aux_schema::load_authorities(&*net_forced.peer(0).client().as_client())
			.expect("authority set persisted");
	assert_eq!(set_forced.set_id, 1);
	assert_eq!(set_forced.current_authorities, next_classical);

	// 3. Post-PQ activation (pq_grandpa_from_set_id == Some(1) in parent state):
	// legacy-encoded digests are ignored while canonical tagged digests are recognized.
	let mut net_post = GrandpaTestNet::new(TestApi::new(genesis_authorities.clone()), 1, 0);
	net_post.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		builder
			.push_storage_change(b":pq_grandpa_from_set_id".to_vec(), Some(1u64.encode()))
			.unwrap();
		builder.build().unwrap().block
	});
	net_post.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		builder
			.push_deposit_log_digest_item(DigestItem::Consensus(
				GRANDPA_ENGINE_ID,
				legacy_digest.clone(),
			))
			.unwrap();
		builder.build().unwrap().block
	});
	let set_post: AuthoritySet<Hash, BlockNumber> =
		aux_schema::load_authorities(&*net_post.peer(0).client().as_client())
			.expect("authority set persisted");
	assert_eq!(set_post.set_id, 0);
	assert_eq!(set_post.pending_changes().count(), 0);
	assert_eq!(set_post.current_authorities, genesis_authorities);

	// Canonical PQ-tagged ScheduledChange on top of pq_grandpa_from_set_id == Some(1) IS accepted.
	let ml_pk = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44
		.public_from_seed(&[55u8; 32])
		.unwrap();
	let ml_id = AuthorityId::new(subtensor_pq_consensus::ConsensusSchemeId::MlDsa44, ml_pk).unwrap();
	let next_pq = vec![(ml_id, 1)];
	let canonical_pq_digest = sp_consensus_grandpa::ConsensusLog::<BlockNumber>::ScheduledChange(
		ScheduledChange { next_authorities: next_pq.clone(), delay: 0 },
	)
	.encode_for_digest();
	net_post.peer(0).generate_blocks(1, BlockOrigin::File, |mut builder| {
		builder
			.push_deposit_log_digest_item(DigestItem::Consensus(
				GRANDPA_ENGINE_ID,
				canonical_pq_digest.clone(),
			))
			.unwrap();
		builder.build().unwrap().block
	});
	let set_post_pq: AuthoritySet<Hash, BlockNumber> =
		aux_schema::load_authorities(&*net_post.peer(0).client().as_client())
			.expect("authority set persisted");
	let pending_pq: Vec<_> = set_post_pq.pending_changes().collect();
	assert_eq!(pending_pq.len(), 1);
	assert_eq!(pending_pq[0].next_authorities, next_pq);
}

// Scheduled PQ activation must not halt a still-active classical Ed25519 authority set
// when client set_id is ahead of runtime CurrentSetId (e.g., Testnet client set 8 vs
// runtime threshold 7), and persisted pre-PQ justifications must use raw v498 32-byte IDs.
// PROTECTED_REGRESSION: changes require explicit human approval.
#[tokio::test]
async fn scheduled_pq_activation_does_not_halt_legacy_set_under_runtime_client_set_id_skew() {
	use codec::DecodeAll;
	use sc_client_api::BlockBackend;
	use subtensor_pq_consensus::{
		ConsensusSchemeId, PqAuthorityId, GRANDPA_CONTEXT, PQ_CRYPTO_ID,
	};

	struct SkewKeystore {
		ed_inner: sp_keystore::testing::MemoryKeystore,
		pq_keys: Vec<(PqAuthorityId, ConsensusSchemeId, Vec<u8>)>,
	}
	impl sp_keystore::Keystore for SkewKeystore {
		fn sign_with(
			&self,
			id: sp_core::crypto::KeyTypeId,
			crypto_id: sp_core::crypto::CryptoTypeId,
			public: &[u8],
			msg: &[u8],
		) -> Result<Option<Vec<u8>>, sp_keystore::Error> {
			if id == sp_application_crypto::key_types::GRANDPA && crypto_id == PQ_CRYPTO_ID {
				for (pk, scheme, seed) in &self.pq_keys {
					if pk.to_raw_vec() == public {
						return Ok(scheme.sign(seed, msg, GRANDPA_CONTEXT, None));
					}
				}
				return Ok(None);
			}
			self.ed_inner.sign_with(id, crypto_id, public, msg)
		}
		fn sr25519_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::sr25519::Public> {
			self.ed_inner.sr25519_public_keys(id)
		}
		fn sr25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::sr25519::Public, sp_keystore::Error> {
			self.ed_inner.sr25519_generate_new(id, seed)
		}
		fn sr25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::sr25519::Signature>, sp_keystore::Error> {
			self.ed_inner.sr25519_sign(id, public, msg)
		}
		fn sr25519_vrf_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			data: &sp_core::sr25519::vrf::VrfSignData,
		) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, sp_keystore::Error> {
			self.ed_inner.sr25519_vrf_sign(id, public, data)
		}
		fn sr25519_vrf_pre_output(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			input: &sp_core::sr25519::vrf::VrfInput,
		) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, sp_keystore::Error> {
			self.ed_inner.sr25519_vrf_pre_output(id, public, input)
		}
		fn ed25519_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ed25519::Public> {
			self.ed_inner.ed25519_public_keys(id)
		}
		fn ed25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ed25519::Public, sp_keystore::Error> {
			self.ed_inner.ed25519_generate_new(id, seed)
		}
		fn ed25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ed25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ed25519::Signature>, sp_keystore::Error> {
			self.ed_inner.ed25519_sign(id, public, msg)
		}
		fn ecdsa_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
			self.ed_inner.ecdsa_public_keys(id)
		}
		fn ecdsa_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ecdsa::Public, sp_keystore::Error> {
			self.ed_inner.ecdsa_generate_new(id, seed)
		}
		fn ecdsa_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.ed_inner.ecdsa_sign(id, public, msg)
		}
		fn ecdsa_sign_prehashed(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8; 32],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.ed_inner.ecdsa_sign_prehashed(id, public, msg)
		}
		fn insert(
			&self,
			id: sp_core::crypto::KeyTypeId,
			suri: &str,
			public: &[u8],
		) -> Result<(), ()> {
			self.ed_inner.insert(id, suri, public)
		}
		fn keys(&self, id: sp_core::crypto::KeyTypeId) -> Result<Vec<Vec<u8>>, sp_keystore::Error> {
			self.ed_inner.keys(id)
		}
		fn has_keys(&self, public_keys: &[(Vec<u8>, sp_core::crypto::KeyTypeId)]) -> bool {
			public_keys.iter().all(|(pk, id)| {
				if *id == sp_application_crypto::key_types::GRANDPA &&
					self.pq_keys.iter().any(|(known, _, _)| known.to_raw_vec() == *pk)
				{
					return true;
				}
				self.ed_inner.has_keys(&[(pk.clone(), *id)])
			})
		}
	}

	let legacy_peers = [Ed25519Keyring::Alice, Ed25519Keyring::Bob];
	let legacy_authorities = make_ids(&legacy_peers);
	let ml_seeds = [[31u8; 32], [32u8; 32]];
	let ml_ids: Vec<PqAuthorityId> = ml_seeds
		.iter()
		.map(|seed| {
			PqAuthorityId::new(
				ConsensusSchemeId::MlDsa44,
				ConsensusSchemeId::MlDsa44.public_from_seed(seed).unwrap(),
			)
			.unwrap()
		})
		.collect();
	let ml_set: AuthorityList = ml_ids.iter().cloned().map(|id| (id, 1)).collect();

	// Runtime reports pq_grandpa_from_set_id = Some(7) while client authority set is STILL
	// legacy Ed25519 at set_id = 8 (Testnet skew: client set 8 >= runtime threshold 7!).
	let api = TestApi::new(legacy_authorities.clone()).with_pq_grandpa_from_set_id(Some(7));
	let net = Arc::new(Mutex::new(GrandpaTestNet::new(api, 2, 0)));

	let mut voters = Vec::new();
	for idx in 0..2 {
		let ed_inner = sp_keystore::testing::MemoryKeystore::new();
		ed_inner
			.ed25519_generate_new(
				sp_application_crypto::key_types::GRANDPA,
				Some(&legacy_peers[idx].to_seed()),
			)
			.unwrap();
		let ks: KeystorePtr = Arc::new(SkewKeystore {
			ed_inner,
			pq_keys: vec![(ml_ids[idx].clone(), ConsensusSchemeId::MlDsa44, ml_seeds[idx].to_vec())],
		});
		let (net_service, link, sync, notification_service) = {
			let mut net = net.lock();
			let link = net.peers[idx].data.lock().take().expect("link initialized");
			// Advance the local persisted client set_id to 8 while keeping legacy Ed25519 keys.
			{
				let mut set = link.shared_authority_set().inner_locked();
				set.set_id = 8;
				let client = net.peers[idx].client().as_client();
				aux_schema::update_authority_set::<Block, _, _>(&set, None, |insert| {
					client.insert_aux(insert, [])
				})
				.unwrap();
			}
			link.shared_authority_set().sync_pq_grandpa_activation();
			(
				net.peers[idx].network_service().clone(),
				link,
				net.peers[idx].sync_service().clone(),
				net.peers[idx]
					.take_notification_service(&grandpa_protocol_name::NAME.into())
					.unwrap(),
			)
		};
		let params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 1,
				keystore: Some(ks),
				name: Some(format!("skew-peer#{idx}")),
				local_role: Role::Authority,
				observer_enabled: false,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};
		voters.push(run_grandpa_voter(params).expect("voter starts"));
	}

	// Block 1: ordinary legacy block finalized under client set 8 while runtime threshold is 7!
	net.lock().peer(0).push_blocks(1, false);
	net.lock().run_until_sync().await;

	{
		let net_for_prod = net.clone();
		let client = net.lock().peers[0].client().clone();
		let ml_set_for_block = ml_set.clone();
		let block_production = client
			.finality_notification_stream()
			.take_while(|n| future::ready(n.header.number() < &3))
			.for_each(move |n| {
				match n.header.number() {
					1 => {
						// Block 2: ScheduledChange to ML-DSA-44 (client set 8 -> set 9).
						let ml_set = ml_set_for_block.clone();
						net_for_prod.lock().peer(0).generate_blocks(
							1,
							BlockOrigin::File,
							move |mut builder| {
								add_scheduled_change(
									&mut builder,
									ScheduledChange { next_authorities: ml_set.clone(), delay: 0 },
								);
								builder.build().unwrap().block
							},
						);
					},
					2 => {
						// Block 3: finalized by ML-DSA-44 set 9.
						net_for_prod.lock().peer(0).push_blocks(1, false);
					},
					_ => {},
				}
				future::ready(())
			});
		tokio::spawn(block_production);
	}

	for voter in voters {
		tokio::spawn(voter);
	}

	let mut finality_notifications = Vec::new();
	for idx in 0..2 {
		let client = net.lock().peers[idx].client().clone();
		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &3))
				.for_each(|_| future::ready(())),
		);
	}
	run_until_complete(future::join_all(finality_notifications), &net).await;

	for idx in 0..2 {
		let client = net.lock().peer(idx).client().as_client();
		assert_eq!(client.chain_info().finalized_number, 3);
		let set: AuthoritySet<Hash, BlockNumber> =
			aux_schema::load_authorities(&*client).expect("authority set persisted");
		assert_eq!(set.set_id, 9);
		assert_eq!(set.current_authorities, ml_set);

		// Verify persisted block #1 justification is in exact v498 raw 32-byte legacy format (#3)
		// (cannot decode canonically as tagged IDs, decodes via decode_legacy_from).
		let block1_hash = client.hash(1).unwrap().unwrap();
		let raw_just1 = client
			.justifications(block1_hash)
			.unwrap()
			.and_then(|j| j.into_justification(GRANDPA_ENGINE_ID))
			.expect("block #1 justification persisted");
		assert!(
			GrandpaJustification::<Block>::decode_all(&mut &raw_just1[..]).is_err(),
			"pre-PQ block justification must use v498 raw 32-byte IDs, not tagged IDs"
		);
		let mut legacy_in = raw_just1.as_slice();
		let decoded_legacy = GrandpaJustification::<Block>::decode_legacy_from(&mut legacy_in)
			.expect("v498 raw decoder must decode pre-PQ block justification");
		assert!(legacy_in.is_empty());
		assert!(decoded_legacy.is_legacy());

		// Verify post-PQ block #3 justification uses canonical tagged PQ format.
		let block3_hash = client.hash(3).unwrap().unwrap();
		let raw_just3 = client
			.justifications(block3_hash)
			.unwrap()
			.and_then(|j| j.into_justification(GRANDPA_ENGINE_ID))
			.expect("block #3 justification persisted");
		let decoded_pq = GrandpaJustification::<Block>::decode_all(&mut &raw_just3[..])
			.expect("post-PQ block justification must use canonical tagged format");
		assert!(!decoded_pq.is_legacy());
	}
}

// Initial forced PQ activation must not deadlock when canon_hash predates runtime
// PqGrandpaFromSetId or when an unfinalized prior ScheduledChange causes client set_id
// to advance once (0 -> 1) while runtime CurrentSetId advances twice (0 -> 1 -> 2).
// PROTECTED_REGRESSION: changes require explicit human approval.
#[tokio::test]
async fn initial_forced_pq_activation_advances_finality_past_pre_activation_canon_and_unfinalized_change() {
	use subtensor_pq_consensus::{
		ConsensusSchemeId, PqAuthorityId, GRANDPA_CONTEXT, PQ_CRYPTO_ID,
	};

	struct ForcedKeystore {
		ed_inner: sp_keystore::testing::MemoryKeystore,
		pq_keys: Vec<(PqAuthorityId, ConsensusSchemeId, Vec<u8>)>,
	}
	impl sp_keystore::Keystore for ForcedKeystore {
		fn sign_with(
			&self,
			id: sp_core::crypto::KeyTypeId,
			crypto_id: sp_core::crypto::CryptoTypeId,
			public: &[u8],
			msg: &[u8],
		) -> Result<Option<Vec<u8>>, sp_keystore::Error> {
			if id == sp_application_crypto::key_types::GRANDPA && crypto_id == PQ_CRYPTO_ID {
				for (pk, scheme, seed) in &self.pq_keys {
					if pk.to_raw_vec() == public {
						return Ok(scheme.sign(seed, msg, GRANDPA_CONTEXT, None));
					}
				}
				return Ok(None);
			}
			self.ed_inner.sign_with(id, crypto_id, public, msg)
		}
		fn sr25519_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::sr25519::Public> {
			self.ed_inner.sr25519_public_keys(id)
		}
		fn sr25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::sr25519::Public, sp_keystore::Error> {
			self.ed_inner.sr25519_generate_new(id, seed)
		}
		fn sr25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::sr25519::Signature>, sp_keystore::Error> {
			self.ed_inner.sr25519_sign(id, public, msg)
		}
		fn sr25519_vrf_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			data: &sp_core::sr25519::vrf::VrfSignData,
		) -> Result<Option<sp_core::sr25519::vrf::VrfSignature>, sp_keystore::Error> {
			self.ed_inner.sr25519_vrf_sign(id, public, data)
		}
		fn sr25519_vrf_pre_output(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::sr25519::Public,
			input: &sp_core::sr25519::vrf::VrfInput,
		) -> Result<Option<sp_core::sr25519::vrf::VrfPreOutput>, sp_keystore::Error> {
			self.ed_inner.sr25519_vrf_pre_output(id, public, input)
		}
		fn ed25519_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ed25519::Public> {
			self.ed_inner.ed25519_public_keys(id)
		}
		fn ed25519_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ed25519::Public, sp_keystore::Error> {
			self.ed_inner.ed25519_generate_new(id, seed)
		}
		fn ed25519_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ed25519::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ed25519::Signature>, sp_keystore::Error> {
			self.ed_inner.ed25519_sign(id, public, msg)
		}
		fn ecdsa_public_keys(&self, id: sp_core::crypto::KeyTypeId) -> Vec<sp_core::ecdsa::Public> {
			self.ed_inner.ecdsa_public_keys(id)
		}
		fn ecdsa_generate_new(
			&self,
			id: sp_core::crypto::KeyTypeId,
			seed: Option<&str>,
		) -> Result<sp_core::ecdsa::Public, sp_keystore::Error> {
			self.ed_inner.ecdsa_generate_new(id, seed)
		}
		fn ecdsa_sign(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.ed_inner.ecdsa_sign(id, public, msg)
		}
		fn ecdsa_sign_prehashed(
			&self,
			id: sp_core::crypto::KeyTypeId,
			public: &sp_core::ecdsa::Public,
			msg: &[u8; 32],
		) -> Result<Option<sp_core::ecdsa::Signature>, sp_keystore::Error> {
			self.ed_inner.ecdsa_sign_prehashed(id, public, msg)
		}
		fn insert(
			&self,
			id: sp_core::crypto::KeyTypeId,
			suri: &str,
			public: &[u8],
		) -> Result<(), ()> {
			self.ed_inner.insert(id, suri, public)
		}
		fn keys(&self, id: sp_core::crypto::KeyTypeId) -> Result<Vec<Vec<u8>>, sp_keystore::Error> {
			self.ed_inner.keys(id)
		}
		fn has_keys(&self, public_keys: &[(Vec<u8>, sp_core::crypto::KeyTypeId)]) -> bool {
			public_keys.iter().all(|(pk, id)| {
				if *id == sp_application_crypto::key_types::GRANDPA &&
					self.pq_keys.iter().any(|(known, _, _)| known.to_raw_vec() == *pk)
				{
					return true;
				}
				self.ed_inner.has_keys(&[(pk.clone(), *id)])
			})
		}
	}

	// Genesis authorities (offline / unable to finalize); runtime reports pq_grandpa_from_set_id = None
	// at finalized block #0 so any voter reading activation from canon_hash #0 would deadlock.
	let offline_legacy = make_ids(&[Ed25519Keyring::Charlie, Ed25519Keyring::Dave]);
	let stale_scheduled = make_ids(&[Ed25519Keyring::Eve, Ed25519Keyring::Ferdie]);
	let ml_seeds = [[41u8; 32], [42u8; 32]];
	let ml_ids: Vec<PqAuthorityId> = ml_seeds
		.iter()
		.map(|seed| {
			PqAuthorityId::new(
				ConsensusSchemeId::MlDsa44,
				ConsensusSchemeId::MlDsa44.public_from_seed(seed).unwrap(),
			)
			.unwrap()
		})
		.collect();
	let ml_set: AuthorityList = ml_ids.iter().cloned().map(|id| (id, 1)).collect();

	let api = TestApi::new(offline_legacy).with_pq_grandpa_from_set_id(None);
	let net = Arc::new(Mutex::new(GrandpaTestNet::new(api, 2, 0)));

	// Block #1: prior unfinalized ScheduledChange (simulates runtime advancing CurrentSetId 0 -> 1
	// while finality stays stalled at #0).
	{
		let stale = stale_scheduled.clone();
		net.lock().peer(0).generate_blocks(1, BlockOrigin::File, move |mut builder| {
			add_scheduled_change(
				&mut builder,
				ScheduledChange { next_authorities: stale.clone(), delay: 0 },
			);
			builder.build().unwrap().block
		});
	}
	// Block #2: ForcedChange(median_last_finalized = 0, delay = 1, next_authorities = ml_set).
	{
		let ml_set_for_block = ml_set.clone();
		net.lock().peer(0).generate_blocks(1, BlockOrigin::File, move |mut builder| {
			add_forced_change(
				&mut builder,
				0,
				ScheduledChange { next_authorities: ml_set_for_block.clone(), delay: 1 },
			);
			builder.build().unwrap().block
		});
	}
	// Block #3: enacts the forced change! Client advances set_id 0 -> 1 with ml_set anchored
	// at canon_number = 0 (where pq_grandpa_from_set_id == None!).
	net.lock().peer(0).push_blocks(1, false);
	// Block #4: post-recovery block to be finalized by ml_set.
	net.lock().peer(0).push_blocks(1, false);
	net.lock().run_until_sync().await;

	let mut voters = Vec::new();
	for idx in 0..2 {
		let ed_inner = sp_keystore::testing::MemoryKeystore::new();
		let ks: KeystorePtr = Arc::new(ForcedKeystore {
			ed_inner,
			pq_keys: vec![(ml_ids[idx].clone(), ConsensusSchemeId::MlDsa44, ml_seeds[idx].to_vec())],
		});
		let (net_service, link, sync, notification_service) = {
			let mut net = net.lock();
			let link = net.peers[idx].data.lock().take().expect("link initialized");
			(
				net.peers[idx].network_service().clone(),
				link,
				net.peers[idx].sync_service().clone(),
				net.peers[idx]
					.take_notification_service(&grandpa_protocol_name::NAME.into())
					.unwrap(),
			)
		};
		let params = GrandpaParams {
			config: Config {
				gossip_duration: TEST_GOSSIP_DURATION,
				justification_generation_period: 1,
				keystore: Some(ks),
				name: Some(format!("forced-peer#{idx}")),
				local_role: Role::Authority,
				observer_enabled: false,
				telemetry: None,
				protocol_name: grandpa_protocol_name::NAME.into(),
			},
			link,
			network: net_service,
			sync,
			notification_service,
			voting_rule: (),
			prometheus_registry: None,
			shared_voter_state: SharedVoterState::empty(),
			telemetry: None,
			offchain_tx_pool_factory: OffchainTransactionPoolFactory::new(
				RejectAllTxPool::default(),
			),
		};
		voters.push(run_grandpa_voter(params).expect("voter starts"));
	}

	for voter in voters {
		tokio::spawn(voter);
	}

	let mut finality_notifications = Vec::new();
	for idx in 0..2 {
		let client = net.lock().peers[idx].client().clone();
		finality_notifications.push(
			client
				.finality_notification_stream()
				.take_while(|n| future::ready(n.header.number() < &4))
				.for_each(|_| future::ready(())),
		);
	}
	run_until_complete(future::join_all(finality_notifications), &net).await;

	for idx in 0..2 {
		let client = net.lock().peer(idx).client().as_client();
		assert_eq!(client.chain_info().finalized_number, 4);
		let set: AuthoritySet<Hash, BlockNumber> =
			aux_schema::load_authorities(&*client).expect("authority set persisted");
		assert_eq!(set.set_id, 1);
		assert_eq!(set.current_authorities, ml_set);
	}
}

// PROTECTED_REGRESSION: startup recovers a forced PQ handoff signaled at the finalized tip;
// changes require explicit human approval.
#[tokio::test]
async fn late_upgrade_recovers_forced_handoff_at_finalized_tip() {
	use sc_client_api::backend::Finalizer;
	let initial = make_ids(&[Ed25519Keyring::Alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq = AuthorityId::new(scheme, scheme.public_from_seed(&[11; 32]).unwrap()).unwrap();
	let forced_set = vec![(pq, 1)];
	let mut net = GrandpaTestNet::new(TestApi::new(initial), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();
	let mut builder = BlockBuilderBuilder::new(&*client)
		.on_parent_block(client.info().genesis_hash)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	builder
		.push_storage_change(b":pq_grandpa_authorities".to_vec(), Some(forced_set.encode()))
		.unwrap();
	add_forced_change(
		&mut builder,
		0,
		ScheduledChange { next_authorities: forced_set.clone(), delay: 0 },
	);
	let block = builder.build().unwrap().block;
	let handoff = block.header.hash();
	let mut params = BlockImportParams::new(BlockOrigin::File, block.header);
	params.body = Some(block.extrinsics);
	params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params).await.unwrap();
	client.finalize_block(handoff, None, true).unwrap();

	for _ in 0..2 {
		let (_, _, link) = net.make_block_import(peer.clone());
		assert_eq!(
			link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
			(1, forced_set.clone()),
		);
	}
}

// PROTECTED_REGRESSION: startup recovers ordinary and forced PQ handoffs signaled below the
// finalized tip when a legacy database finalized past the signaling block; changes require
// explicit human approval.
#[tokio::test]
async fn late_upgrade_recovers_ordinary_and_forced_handoffs_below_finalized_tip() {
	use sc_client_api::backend::Finalizer;
	let alice = Ed25519Keyring::Alice;
	let initial = make_ids(&[alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq_a = AuthorityId::new(scheme, scheme.public_from_seed(&[12; 32]).unwrap()).unwrap();
	let pq_b = AuthorityId::new(scheme, scheme.public_from_seed(&[13; 32]).unwrap()).unwrap();
	let mixed = vec![(initial[0].0.clone(), 3), (pq_a, 1)];
	let full_pq = vec![(pq_b, 1)];

	// 1. Ordinary zero-delay handoff below finalized tip (finalized past block #1 to #3).
	{
		let mut net = GrandpaTestNet::new(TestApi::new(initial.clone()), 1, 0);
		let peer = net.peer(0).client().clone();
		let client = peer.as_client();
		let mut builder = BlockBuilderBuilder::new(&*client)
			.on_parent_block(client.info().genesis_hash)
			.fetch_parent_block_number(&*client)
			.unwrap()
			.build()
			.unwrap();
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: mixed.clone(), delay: 0 },
		);
		let b1 = builder.build().unwrap().block;
		let mut parent = b1.header.hash();
		let mut params = BlockImportParams::new(BlockOrigin::File, b1.header);
		params.body = Some(b1.extrinsics);
		params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		(&*client).import_block(params).await.unwrap();
		for _ in 2..=3 {
			let b = BlockBuilderBuilder::new(&*client)
				.on_parent_block(parent)
				.fetch_parent_block_number(&*client)
				.unwrap()
				.build()
				.unwrap()
				.build()
				.unwrap()
				.block;
			parent = b.header.hash();
			let mut params = BlockImportParams::new(BlockOrigin::File, b.header);
			params.body = Some(b.extrinsics);
			params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
			(&*client).import_block(params).await.unwrap();
		}
		client.finalize_block(parent, None, true).unwrap();
		assert_eq!(client.info().finalized_number, 3);

		let (_, _, link) = net.make_block_import(peer.clone());
		assert_eq!(
			link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
			(1, mixed.clone()),
		);
	}

	// 2. Ordinary delayed handoff signaled at finalized block #1 (delay=3, eff=#4),
	//    with finalized tip at #2 and best block at #4.
	{
		let mut net = GrandpaTestNet::new(TestApi::new(initial.clone()), 1, 0);
		let peer = net.peer(0).client().clone();
		let client = peer.as_client();
		let mut builder = BlockBuilderBuilder::new(&*client)
			.on_parent_block(client.info().genesis_hash)
			.fetch_parent_block_number(&*client)
			.unwrap()
			.build()
			.unwrap();
		add_scheduled_change(
			&mut builder,
			ScheduledChange { next_authorities: mixed.clone(), delay: 3 },
		);
		let b1 = builder.build().unwrap().block;
		let mut parent = b1.header.hash();
		let mut params = BlockImportParams::new(BlockOrigin::File, b1.header);
		params.body = Some(b1.extrinsics);
		params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		(&*client).import_block(params).await.unwrap();
		let mut h2 = parent;
		let mut h4 = parent;
		for n in 2..=4 {
			let b = BlockBuilderBuilder::new(&*client)
				.on_parent_block(parent)
				.fetch_parent_block_number(&*client)
				.unwrap()
				.build()
				.unwrap()
				.build()
				.unwrap()
				.block;
			parent = b.header.hash();
			if n == 2 {
				h2 = parent;
			}
			if n == 4 {
				h4 = parent;
			}
			let mut params = BlockImportParams::new(BlockOrigin::File, b.header);
			params.body = Some(b.extrinsics);
			params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
			(&*client).import_block(params).await.unwrap();
		}
		client.finalize_block(h2, None, true).unwrap();
		let (_, just, link) = net.make_block_import(peer.clone());
		assert_eq!(
			link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
			(0, initial.clone()),
		);
		assert_eq!(just.unwrap().on_start().await, vec![(h4, 4)]);
	}

	// 3. Forced handoff signaled at block #1 below finalized tip #3.
	{
		let mut net = GrandpaTestNet::new(TestApi::new(initial), 1, 0);
		let peer = net.peer(0).client().clone();
		let client = peer.as_client();
		let mut builder = BlockBuilderBuilder::new(&*client)
			.on_parent_block(client.info().genesis_hash)
			.fetch_parent_block_number(&*client)
			.unwrap()
			.build()
			.unwrap();
		builder
			.push_storage_change(b":pq_grandpa_authorities".to_vec(), Some(full_pq.encode()))
			.unwrap();
		add_forced_change(
			&mut builder,
			0,
			ScheduledChange { next_authorities: full_pq.clone(), delay: 0 },
		);
		let b1 = builder.build().unwrap().block;
		let mut parent = b1.header.hash();
		let mut params = BlockImportParams::new(BlockOrigin::File, b1.header);
		params.body = Some(b1.extrinsics);
		params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		(&*client).import_block(params).await.unwrap();
		for _ in 2..=3 {
			let b = BlockBuilderBuilder::new(&*client)
				.on_parent_block(parent)
				.fetch_parent_block_number(&*client)
				.unwrap()
				.build()
				.unwrap()
				.build()
				.unwrap()
				.block;
			parent = b.header.hash();
			let mut params = BlockImportParams::new(BlockOrigin::File, b.header);
			params.body = Some(b.extrinsics);
			params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
			(&*client).import_block(params).await.unwrap();
		}
		client.finalize_block(parent, None, true).unwrap();
		let (_, _, link) = net.make_block_import(peer.clone());
		assert_eq!(
			link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
			(1, full_pq),
		);
	}
}

// PROTECTED_REGRESSION: a missed forced PQ handoff that depends on an unfinalized missed
// scheduled predecessor does not abort startup and enacts once the predecessor finalizes;
// changes require explicit human approval.
#[tokio::test]
async fn late_upgrade_defers_forced_handoff_until_scheduled_predecessor_finalizes() {
	let alice = Ed25519Keyring::Alice;
	let initial = make_ids(&[alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq_a = AuthorityId::new(scheme, scheme.public_from_seed(&[14; 32]).unwrap()).unwrap();
	let pq_b = AuthorityId::new(scheme, scheme.public_from_seed(&[15; 32]).unwrap()).unwrap();
	let scheduled_set = vec![(initial[0].0.clone(), 3), (pq_a, 1)];
	let forced_set = vec![(pq_b, 1)];

	let mut net = GrandpaTestNet::new(TestApi::new(initial.clone()), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();

	// Block #1: scheduled PQ handoff (delay=0, eff=#1), unfinalized.
	let mut builder1 = BlockBuilderBuilder::new(&*client)
		.on_parent_block(client.info().genesis_hash)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	add_scheduled_change(
		&mut builder1,
		ScheduledChange { next_authorities: scheduled_set.clone(), delay: 0 },
	);
	let b1 = builder1.build().unwrap().block;
	let h1 = b1.header.hash();
	let mut params1 = BlockImportParams::new(BlockOrigin::File, b1.header);
	params1.body = Some(b1.extrinsics);
	params1.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params1).await.unwrap();

	// Block #2: forced PQ handoff (delay=0, median_last_finalized=1, eff=#2), depends on #1.
	let mut builder2 = BlockBuilderBuilder::new(&*client)
		.on_parent_block(h1)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	builder2
		.push_storage_change(b":pq_grandpa_authorities".to_vec(), Some(forced_set.encode()))
		.unwrap();
	add_forced_change(
		&mut builder2,
		1,
		ScheduledChange { next_authorities: forced_set.clone(), delay: 0 },
	);
	let b2 = builder2.build().unwrap().block;
	let mut params2 = BlockImportParams::new(BlockOrigin::File, b2.header);
	params2.body = Some(b2.extrinsics);
	params2.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params2).await.unwrap();

	// Startup must NOT abort; it keeps set 0 active and requests #1's justification.
	let (_, just, link) = net.make_block_import(peer.clone());
	let mut just = just.unwrap();
	assert_eq!(
		link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
		(0, initial),
	);
	assert_eq!(just.on_start().await, vec![(h1, 1)]);

	// Importing #1's set-0 justification finalizes #1 (enacting set 1) and immediately
	// enacts the deferred forced handoff at #2 (advancing to set 2).
	let vote = finality_grandpa::Precommit { target_hash: h1, target_number: 1 };
	let payload = sp_consensus_grandpa::localized_payload(
		1,
		0,
		&finality_grandpa::Message::Precommit(vote.clone()),
	);
	let commit = finality_grandpa::Commit {
		target_hash: h1,
		target_number: 1,
		precommits: vec![finality_grandpa::SignedPrecommit {
			precommit: vote,
			signature: alice.sign(&payload).into(),
			id: alice.public().into(),
		}],
	};
	let proof = GrandpaJustification::from_commit(&client, 1, commit)
		.unwrap()
		.encode_with_legacy();
	just.import_justification(h1, 1, (GRANDPA_ENGINE_ID, proof)).await.unwrap();

	assert_eq!(
		link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
		(2, forced_set),
	);
}

// PROTECTED_REGRESSION: missing/pruned historical runtime state at forced enactment does not
// abort startup during PQ GRANDPA recovery; changes require explicit human approval.
#[tokio::test]
async fn late_upgrade_recovers_forced_handoff_when_historical_state_is_pruned() {
	struct PrunedRuntimeClient<C> {
		inner: Arc<C>,
		api: TestApi,
	}
	impl<C: AuxStore> AuxStore for PrunedRuntimeClient<C> {
		fn insert_aux<
			'a,
			'b: 'a,
			'c: 'a,
			I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
			D: IntoIterator<Item = &'a &'b [u8]>,
		>(
			&self,
			insert: I,
			delete: D,
		) -> sp_blockchain::Result<()> {
			self.inner.insert_aux(insert, delete)
		}
		fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
			self.inner.get_aux(key)
		}
	}
	impl<BE: Backend<Block>, C: Finalizer<Block, BE>> Finalizer<Block, BE> for PrunedRuntimeClient<C> {
		fn apply_finality(
			&self,
			operation: &mut sc_client_api::ClientImportOperation<Block, BE>,
			block: Hash,
			justification: Option<sp_runtime::Justification>,
			notify: bool,
		) -> sp_blockchain::Result<()> {
			self.inner.apply_finality(operation, block, justification, notify)
		}
		fn finalize_block(
			&self,
			block: Hash,
			justification: Option<sp_runtime::Justification>,
			notify: bool,
		) -> sp_blockchain::Result<()> {
			self.inner.finalize_block(block, justification, notify)
		}
		fn stored_justifications(
			&self,
			block: Hash,
		) -> sp_blockchain::Result<Option<sp_runtime::Justifications>> {
			self.inner.stored_justifications(block)
		}
		fn append_justification(
			&self,
			block: Hash,
			justification: sp_runtime::Justification,
		) -> sp_blockchain::Result<()> {
			self.inner.append_justification(block, justification)
		}
	}
	impl<C: HeaderBackend<Block>> HeaderBackend<Block> for PrunedRuntimeClient<C> {
		fn header(&self, hash: Hash) -> sp_blockchain::Result<Option<<Block as BlockT>::Header>> {
			self.inner.header(hash)
		}
		fn info(&self) -> sp_blockchain::Info<Block> {
			self.inner.info()
		}
		fn status(&self, hash: Hash) -> sp_blockchain::Result<sp_blockchain::BlockStatus> {
			self.inner.status(hash)
		}
		fn number(&self, hash: Hash) -> sp_blockchain::Result<Option<BlockNumber>> {
			self.inner.number(hash)
		}
		fn hash(&self, number: BlockNumber) -> sp_blockchain::Result<Option<Hash>> {
			self.inner.hash(number)
		}
	}
	impl<C: HeaderMetadata<Block, Error = ClientError>> HeaderMetadata<Block>
		for PrunedRuntimeClient<C>
	{
		type Error = ClientError;
		fn header_metadata(
			&self,
			hash: Hash,
		) -> Result<sp_blockchain::CachedHeaderMetadata<Block>, Self::Error> {
			self.inner.header_metadata(hash)
		}
		fn insert_header_metadata(
			&self,
			hash: Hash,
			header_metadata: sp_blockchain::CachedHeaderMetadata<Block>,
		) {
			self.inner.insert_header_metadata(hash, header_metadata)
		}
		fn remove_header_metadata(&self, hash: Hash) {
			self.inner.remove_header_metadata(hash)
		}
	}
	impl<C> ProvideRuntimeApi<Block> for PrunedRuntimeClient<C> {
		type Api = RuntimeApi;
		fn runtime_api(&self) -> ApiRef<'_, Self::Api> {
			self.api.runtime_api()
		}
	}

	let initial = make_ids(&[Ed25519Keyring::Alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq = AuthorityId::new(scheme, scheme.public_from_seed(&[16; 32]).unwrap()).unwrap();
	let forced_set = vec![(pq, 1)];
	let mut net = GrandpaTestNet::new(TestApi::new(initial.clone()), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();

	let mut builder = BlockBuilderBuilder::new(&*client)
		.on_parent_block(client.info().genesis_hash)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	add_forced_change(
		&mut builder,
		0,
		ScheduledChange { next_authorities: forced_set.clone(), delay: 0 },
	);
	let block = builder.build().unwrap().block;
	let mut params = BlockImportParams::new(BlockOrigin::File, block.header);
	params.body = Some(block.extrinsics);
	params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params).await.unwrap();

	let wrapped = PrunedRuntimeClient {
		inner: client.clone(),
		api: TestApi::new(initial.clone()).with_pruned_pq_grandpa_state(),
	};
	let mut persistent = aux_schema::load_persistent(
		&*client,
		client.info().genesis_hash,
		0,
		|| Ok(initial.clone()),
	)
	.unwrap();
	let select_chain = sc_consensus::LongestChain::new(peer.as_backend());
	recover_missed_pq_changes::<Block, _, _, _>(&wrapped, &select_chain, &[], &mut persistent)
		.unwrap();
	assert_eq!(persistent.authority_set.current_authority_list(), (1, forced_set));
}

// PROTECTED_REGRESSION: when recovery advances over an already-finalized ordinary PQ handoff
// lacking a stored GRANDPA justification, the node requests, verifies, and persists that
// justification so finality proofs can be served across the boundary; changes require explicit
// human approval.
#[tokio::test]
async fn recovered_finalized_handoff_backfills_missing_justification_for_finality_proofs() {
	use sc_client_api::backend::Finalizer;
	let alice = Ed25519Keyring::Alice;
	let initial = make_ids(&[alice]);
	let scheme = subtensor_pq_consensus::ConsensusSchemeId::MlDsa44;
	let pq = AuthorityId::new(scheme, scheme.public_from_seed(&[17; 32]).unwrap()).unwrap();
	let mixed = vec![(initial[0].0.clone(), 3), (pq, 1)];
	let mut net = GrandpaTestNet::new(TestApi::new(initial), 1, 0);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();

	let mut builder = BlockBuilderBuilder::new(&*client)
		.on_parent_block(client.info().genesis_hash)
		.fetch_parent_block_number(&*client)
		.unwrap()
		.build()
		.unwrap();
	add_scheduled_change(
		&mut builder,
		ScheduledChange { next_authorities: mixed.clone(), delay: 0 },
	);
	let b1 = builder.build().unwrap().block;
	let h1 = b1.header.hash();
	let mut params1 = BlockImportParams::new(BlockOrigin::File, b1.header);
	params1.body = Some(b1.extrinsics);
	params1.fork_choice = Some(ForkChoiceStrategy::LongestChain);
	(&*client).import_block(params1).await.unwrap();
	// Simulate legacy v498 finalizing the handoff block without retaining its justification.
	client.finalize_block(h1, None, true).unwrap();
	assert!(client.stored_justifications(h1).unwrap().is_none());

	let (_, just, link) = net.make_block_import(peer.clone());
	let mut just = just.unwrap();
	assert_eq!(
		link.lock().as_ref().unwrap().shared_authority_set().current_authority_list(),
		(1, mixed),
	);
	// on_start() must request the missing boundary justification for (h1, 1).
	assert_eq!(just.on_start().await, vec![(h1, 1)]);

	// A bogus justification must be rejected and keep the request active.
	assert!(just.import_justification(h1, 1, (GRANDPA_ENGINE_ID, vec![0xde, 0xad])).await.is_err());
	assert_eq!(just.on_start().await, vec![(h1, 1)]);

	// A valid outgoing set-0 justification must be verified, persisted, and cleared from on_start.
	let vote = finality_grandpa::Precommit { target_hash: h1, target_number: 1 };
	let payload = sp_consensus_grandpa::localized_payload(
		1,
		0,
		&finality_grandpa::Message::Precommit(vote.clone()),
	);
	let commit = finality_grandpa::Commit {
		target_hash: h1,
		target_number: 1,
		precommits: vec![finality_grandpa::SignedPrecommit {
			precommit: vote,
			signature: alice.sign(&payload).into(),
			id: alice.public().into(),
		}],
	};
	let proof = GrandpaJustification::from_commit(&client, 1, commit)
		.unwrap()
		.encode_with_legacy();
	just.import_justification(h1, 1, (GRANDPA_ENGINE_ID, proof)).await.unwrap();

	assert!(just.on_start().await.is_empty());
	assert!(client
		.stored_justifications(h1)
		.unwrap()
		.is_some_and(|j| j.get(GRANDPA_ENGINE_ID).is_some()));

	// FinalityProofProvider can now serve a finality proof for block #1!
	let shared_set = link.lock().as_ref().unwrap().shared_authority_set().clone();
	let provider = FinalityProofProvider::new(peer.as_backend(), Some(shared_set));
	assert!(provider.prove_finality(1).unwrap().is_some());
}

// PROTECTED_REGRESSION: a warp-synced classical database (empty AuthoritySetChanges and
// a normal warp-sync header gap below the finalized snapshot) must reopen cleanly without
// returning UnknownBlock during startup PQ recovery; changes require explicit human approval.
#[tokio::test]
async fn warp_synced_classical_database_reopens_across_header_gap() {
	use crate::aux_schema;
	use codec::Encode;
	use sp_blockchain::HeaderBackend;
	use sp_runtime::traits::Header as _;

	struct GapClient<C> {
		inner: Arc<C>,
		missing_number: u64,
	}

	impl<C: HeaderBackend<Block>> HeaderBackend<Block> for GapClient<C> {
		fn header(&self, hash: Hash) -> sp_blockchain::Result<Option<<Block as BlockT>::Header>> {
			let header = self.inner.header(hash)?;
			if header.as_ref().is_some_and(|h| *h.number() == self.missing_number) {
				return Ok(None);
			}
			Ok(header)
		}
		fn info(&self) -> sp_blockchain::Info<Block> {
			self.inner.info()
		}
		fn status(&self, hash: Hash) -> sp_blockchain::Result<sp_blockchain::BlockStatus> {
			self.inner.status(hash)
		}
		fn number(&self, hash: Hash) -> sp_blockchain::Result<Option<u64>> {
			self.inner.number(hash)
		}
		fn hash(&self, number: u64) -> sp_blockchain::Result<Option<Hash>> {
			if number == self.missing_number {
				return Ok(None);
			}
			self.inner.hash(number)
		}
	}

	impl<C: HeaderMetadata<Block, Error = ClientError>> HeaderMetadata<Block> for GapClient<C> {
		type Error = ClientError;
		fn header_metadata(
			&self,
			hash: Hash,
		) -> Result<sp_blockchain::CachedHeaderMetadata<Block>, Self::Error> {
			self.inner.header_metadata(hash)
		}
		fn insert_header_metadata(
			&self,
			hash: Hash,
			header_metadata: sp_blockchain::CachedHeaderMetadata<Block>,
		) {
			self.inner.insert_header_metadata(hash, header_metadata)
		}
		fn remove_header_metadata(&self, hash: Hash) {
			self.inner.remove_header_metadata(hash)
		}
	}

	impl<C: AuxStore> AuxStore for GapClient<C> {
		fn insert_aux<
			'a,
			'b: 'a,
			'c: 'a,
			I: IntoIterator<Item = &'a (&'c [u8], &'c [u8])>,
			D: IntoIterator<Item = &'a &'b [u8]>,
		>(
			&self,
			insert: I,
			delete: D,
		) -> sp_blockchain::Result<()> {
			self.inner.insert_aux(insert, delete)
		}
		fn get_aux(&self, key: &[u8]) -> sp_blockchain::Result<Option<Vec<u8>>> {
			self.inner.get_aux(key)
		}
	}

	impl<B: sc_client_api::backend::Backend<Block>, C: Finalizer<Block, B>> Finalizer<Block, B>
		for GapClient<C>
	{
		fn apply_finality(
			&self,
			import_op: &mut sc_client_api::ClientImportOperation<Block, B>,
			block: Hash,
			justification: Option<sp_runtime::Justification>,
			notify: bool,
		) -> sp_blockchain::Result<()> {
			self.inner.apply_finality(import_op, block, justification, notify)
		}
		fn finalize_block(
			&self,
			block: Hash,
			justification: Option<sp_runtime::Justification>,
			notify: bool,
		) -> sp_blockchain::Result<()> {
			self.inner.finalize_block(block, justification, notify)
		}
	}

	impl<C: sp_api::ProvideRuntimeApi<Block>> sp_api::ProvideRuntimeApi<Block> for GapClient<C> {
		type Api = C::Api;
		fn runtime_api(&self) -> sp_api::ApiRef<'_, Self::Api> {
			self.inner.runtime_api()
		}
	}

	let mut net = GrandpaTestNet::new(
		TestApi::new(vec![(Ed25519Keyring::Alice.public().into(), 1)]),
		1,
		0,
	);
	let peer = net.peer(0).client().clone();
	let client = peer.as_client();
	let select_chain = sc_consensus::LongestChain::new(peer.as_backend());

	// Import and finalize blocks #1, #2, #3 (classical roster, empty AuthoritySetChanges).
	let mut last_hash = client.info().genesis_hash;
	let mut h2 = last_hash;
	for n in 1u64..=3 {
		let block = BlockBuilderBuilder::new(&*client)
			.on_parent_block(last_hash)
			.fetch_parent_block_number(&*client)
			.unwrap()
			.build()
			.unwrap()
			.build()
			.unwrap()
			.block;
		last_hash = block.header.hash();
		if n == 2 {
			h2 = last_hash;
		}
		let mut params = BlockImportParams::new(BlockOrigin::File, block.header);
		params.body = Some(block.extrinsics);
		params.fork_choice = Some(ForkChoiceStrategy::LongestChain);
		(&*client).import_block(params).await.unwrap();
		client.finalize_block(last_hash, None, true).unwrap();
	}

	// Simulate warp-sync header gap at block #1 (below finalized snapshot #2 and tip #3).
	let gap_client = GapClient { inner: client.clone(), missing_number: 1 };
	let auths: AuthorityList = vec![(Ed25519Keyring::Alice.public().into(), 1)];
	let make_persistent = || {
		let set = AuthoritySet::<Hash, u64>::new(
			auths.clone(),
			3,
			fork_tree::ForkTree::new(),
			Vec::new(),
			AuthoritySetChanges::empty(),
		)
		.unwrap();
		let state = crate::environment::VoterSetState::live(3, &set, (last_hash, 3));
		aux_schema::PersistentData { authority_set: set.into(), set_state: state.into() }
	};

	// Case A: Persisted PQ_WARP_FLOOR_KEY at snapshot #2 stops scan cleanly before gap #1.
	let floor_encoded = (h2, 2u64).encode();
	client.insert_aux(&[(crate::PQ_WARP_FLOOR_KEY, floor_encoded.as_slice())], &[]).unwrap();
	let mut persistent_a = make_persistent();
	crate::recover_missed_pq_changes::<Block, _, _, _>(
		&gap_client,
		&select_chain,
		&[],
		&mut persistent_a,
	)
	.expect("reopen with persisted warp floor must succeed");

	// Case B: Legacy warp-synced DB without PQ_WARP_FLOOR_KEY also stops cleanly at gap #1.
	client.insert_aux(&[], &[crate::PQ_WARP_FLOOR_KEY, crate::PQ_SCAN_KEY]).unwrap();
	let mut persistent_b = make_persistent();
	crate::recover_missed_pq_changes::<Block, _, _, _>(
		&gap_client,
		&select_chain,
		&[],
		&mut persistent_b,
	)
	.expect("reopen without warp floor must still stop cleanly at header gap");
}
