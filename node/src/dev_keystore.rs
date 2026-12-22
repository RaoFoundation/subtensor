use stc_shield::MemoryShieldKeystore;
use stp_shield::{Result as TraitResult, ShieldKeystore};

/// A fixed (non-rotating) shield keystore for single-validator dev/manual-seal nodes.
///
/// Announces and decrypts with the current pair of an inner `MemoryShieldKeystore` and never
/// rolls it: in manual-seal mode every block is authored by this node, so rolling would move
/// the decryption key ahead of the key users encrypt to.
pub struct DevShieldKeystore(MemoryShieldKeystore);

impl DevShieldKeystore {
    pub fn new() -> Self {
        Self(MemoryShieldKeystore::new())
    }
}

impl Default for DevShieldKeystore {
    fn default() -> Self {
        Self::new()
    }
}

impl ShieldKeystore for DevShieldKeystore {
    fn roll_for_next_slot(&self) -> TraitResult<()> {
        Ok(())
    }

    fn next_enc_key(&self) -> TraitResult<Vec<u8>> {
        self.0.current_enc_key()
    }

    fn current_enc_key(&self) -> TraitResult<Vec<u8>> {
        self.0.current_enc_key()
    }

    fn current_dec_key(&self) -> TraitResult<Vec<u8>> {
        self.0.current_dec_key()
    }

    fn current_key_pair(&self) -> TraitResult<(Vec<u8>, TraitResult<Vec<u8>>)> {
        self.0.current_key_pair()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn memory_keystore_roll_promotes_next_enc_key_to_current() {
        let ks = MemoryShieldKeystore::new();
        let next = ks.next_enc_key().ok();
        assert!(next.is_some());
        assert_ne!(ks.current_enc_key().ok(), next);
        assert!(ks.roll_for_next_slot().is_ok());
        assert_eq!(ks.current_enc_key().ok(), next);
    }

    #[test]
    fn dev_keystore_keeps_announced_and_current_enc_key_fixed() {
        let ks = DevShieldKeystore::new();
        let before = ks.current_enc_key().ok();
        assert!(before.is_some());
        assert_eq!(ks.next_enc_key().ok(), before);
        assert!(ks.roll_for_next_slot().is_ok());
        assert_eq!(ks.current_enc_key().ok(), before);
        assert_eq!(ks.next_enc_key().ok(), before);
    }
}
