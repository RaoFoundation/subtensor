"""Regression tests for the enforced unreachable-code advisory exclusions."""

import importlib.util
from pathlib import Path
import unittest


spec = importlib.util.spec_from_file_location(
    "audit_exclusions", Path(__file__).with_name("check-audit-feature-exclusions.py")
)
module = importlib.util.module_from_spec(spec)
spec.loader.exec_module(module)


class AuditExclusions(unittest.TestCase):
    def test_fixed_decoder_and_wasmtime_are_allowed(self):
        self.assertEqual(
            module.violations(
                "wasmtime v36.0.25 cache,cranelift,gc,gc-null,runtime\n"
                "ruzstd v0.9.1 std\n"
                "quinn-udp v0.6.3 tracing\n"
            ),
            [],
        )

    def test_each_affected_decoder_fails(self):
        for version in ("0.4.0", "0.6.0", "0.9.0", "0.9.1-alpha.1"):
            with self.subTest(version=version):
                self.assertTrue(module.violations(f"ruzstd v{version} std"))

    def test_reviewed_dns_noise_and_quic_graph_is_allowed(self):
        tree = "\n".join(
            (
                "libp2p v0.54.1 dns,identify,noise,tcp",
                "hickory-proto v0.24.4 (/vendor/hickory-proto-0.24.4) "
                "mdns,socket2,tokio,tokio-runtime",
                "hickory-proto v0.25.2 (/vendor/hickory-proto-0.25.2) ",
                "hickory-proto v0.26.4 access-control,std (*)",
                "hickory-resolver v0.24.4 ipconfig,resolv-conf,system-config,"
                "tokio,tokio-runtime",
                "hickory-resolver v0.26.4 default,system-config,tokio",
                "quinn-udp v0.6.3 tracing",
            )
        )
        self.assertEqual(module.violations(tree), [])

    def test_dns_noise_or_quic_graph_change_fails(self):
        for tree in (
            "libp2p v0.54.1 identify,noise,tcp",
            "libp2p v0.54.1 dns,identify,tcp",
            "libp2p v0.54.1 dns,noise,quic,tcp",
            "libp2p-quic v0.12.0",
            "quinn v0.11.0",
            "quinn-proto v0.11.13",
            "quinn-udp v0.5.14",
            "quinn-udp v0.6.2",
            "hickory-proto v0.24.4 dnssec,tokio",
            "hickory-proto v0.25.2 futures-io,std,tokio,dnssec-ring",
            "hickory-proto v0.26.4 access-control,std,dnssec-aws-lc-rs",
            "hickory-resolver v0.26.4 default,system-config,tokio,dnssec-ring",
            "hickory-proto v0.25.2 futures-io,std",
            "hickory-proto v0.26.2 std,tokio",
            "hickory-resolver v0.24.3 system-config,tokio",
        ):
            with self.subTest(tree=tree):
                self.assertTrue(module.violations(tree))


if __name__ == "__main__":
    unittest.main()
