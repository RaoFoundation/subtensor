#!/usr/bin/env bash
set -euo pipefail

output_file="${1:?usage: rust-setup-preflight.sh GITHUB_OUTPUT}"
contract_dir="${FIREACTIONS_RUNNER_IMAGE_CONTRACT_DIR:-/etc/fireactions-runner-image}"
contract_file="${contract_dir}/image-contract.env"
packages_file="${contract_dir}/packages.txt"

required_packages=(
  build-essential
  clang
  curl
  git
  libssl-dev
  libudev-dev
  llvm
  make
  pkg-config
  protobuf-compiler
  python3
  python3-dev
)

system_ready=false
toolchain_ready=false
missing_package=""

if [[ -r "${contract_file}" && -r "${packages_file}" ]] && command -v dpkg-query >/dev/null 2>&1; then
  system_ready=true
  for package in "${required_packages[@]}"; do
    if ! grep -Fxq -- "${package}" "${packages_file}"; then
      system_ready=false
      missing_package="${package}"
      break
    fi
    package_status="$(dpkg-query -W -f='${db:Status-Abbrev}' "${package}" 2>/dev/null || true)"
    if [[ "${package_status}" != "ii " ]]; then
      system_ready=false
      missing_package="${package}"
      break
    fi
  done
fi

if [[ -r "${contract_file}" ]] \
  && [[ -r rust-toolchain.toml ]] \
  && command -v rustup >/dev/null 2>&1 \
  && command -v cargo >/dev/null 2>&1 \
  && command -v rustc >/dev/null 2>&1; then
  # M17: reuse shared rust-toolchain.toml reader and installed-toolchain matcher in release_archive.py.
  script_dir="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
  requested_toolchain="$(python3 "${script_dir}/release_archive.py" rust-toolchain-channel rust-toolchain.toml 2>/dev/null || true)"
  installed_toolchain=""
  if [[ -n "${requested_toolchain}" ]]; then
    installed_toolchain="$(rustup toolchain list 2>/dev/null \
      | python3 "${script_dir}/release_archive.py" match-rust-toolchain "${requested_toolchain}" 2>/dev/null || true)"
  fi

  if [[ -n "${requested_toolchain}" && -n "${installed_toolchain}" ]]; then
    toolchain_ready=true
    installed_components="$(
      rustup component list --installed --toolchain "${installed_toolchain}" 2>/dev/null || true
    )"
    required_components=(cargo rustc rust-std)
    if [[ -n "${RUST_SETUP_COMPONENTS:-}" ]]; then
      IFS=',' read -r -a extra_components <<< "${RUST_SETUP_COMPONENTS}"
      required_components+=("${extra_components[@]}")
    fi
    for component in "${required_components[@]}"; do
      component="${component//[[:space:]]/}"
      [[ -z "${component}" ]] && continue
      component_ready=false
      while IFS= read -r installed_component; do
        if [[ "${installed_component}" == "${component}" || "${installed_component}" == "${component}-"* ]]; then
          component_ready=true
          break
        fi
      done <<< "${installed_components}"
      if [[ "${component_ready}" != true ]]; then
        toolchain_ready=false
        break
      fi
    done
  fi
fi

{
  echo "system_ready=${system_ready}"
  echo "toolchain_ready=${toolchain_ready}"
} >> "${output_file}"

echo "runner image preflight: system_ready=${system_ready} toolchain_ready=${toolchain_ready}"
# Only our own runners have a contract; GitHub's always install.
if [[ -r "${contract_file}" ]]; then
  if [[ "${system_ready}" != true ]]; then
    echo "::warning::The package ${missing_package:-list} is not in the runner image; installing the system dependencies"
  fi
  if [[ "${toolchain_ready}" != true ]]; then
    echo "::warning::Rust ${requested_toolchain:-of rust-toolchain.toml} with cargo,rustc,rust-std${RUST_SETUP_COMPONENTS:+,${RUST_SETUP_COMPONENTS}} is not in the runner image; downloading it"
  fi
fi
