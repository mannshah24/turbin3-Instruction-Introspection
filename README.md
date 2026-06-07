# 🔮 Instruction Introspection Protocol Suite

> **A dual-program Solana monorepo demonstrating advanced instruction introspection patterns — built with Anchor.**

Instruction introspection is a powerful on-chain verification technique where a
program inspects *sibling instructions within the same transaction* via the
**Instructions sysvar**, rather than trusting externally-supplied data. This
enables trustless, atomic enforcement of cross-instruction invariants — proving
that a preceding instruction actually happened, with the correct shape, accounts,
and signatures.

This repository implements **two independent protocols** in a single Anchor
workspace, each showcasing a distinct introspection use case:

| Program | Pattern | Introspection Target |
| ------- | ------- | -------------------- |
| `dice-bet` | **Custom struct oracle commitment** | A sibling `commit_result` instruction carrying a Borsh-serialized `BetResult` struct, signed by the house authority. |
| `burn-amm` | **SPL-Token burn verification** | A preceding SPL-Token `Burn` instruction that must be validated before any asset payout is released. |

---

## 🚀 Protocol Vision

Traditional Solana programs rely on passed-in account data or CPI return values
for cross-instruction verification. Instruction introspection flips this model —
enabling **zero-trust verification** of sibling instructions within the same
atomic transaction boundary.

This suite explores two production-relevant patterns:

- **Oracle-free settlement** — The dice-bet engine eliminates the need for
  Ed25519 signature-verify instructions by introspecting a custom Borsh struct
  commitment signed by a trusted authority.
- **Burn-gated asset release** — The burn-amm vault enforces that every payout
  is preceded by a cryptographically verified SPL-Token burn, making unauthorized
  withdrawals structurally impossible.

---

## ⚡ Architecture Overview

Both programs leverage the same core introspection primitives:

```rust
use anchor_lang::solana_program::sysvar::instructions::{
    load_current_index_checked,   // identify current instruction index
    load_instruction_at_checked,  // load any instruction from the transaction
};
```

The verifying instruction loads its immediate predecessor and validates:
- **Program ID** — confirms the target program
- **Instruction data** — decodes discriminator + payload
- **Account metas** — verifies account keys and signer status

### Program IDs

| Program | ID |
| ------- | -- |
| `burn-amm` | `Ddx12a2jsnfEeUZ1RcgQYeDcjHtB6sToDwTEuht5tNPU` |
| `dice-bet` | `zDsUsZNjEPWHCFnvEN7QLp935cdRG5PqdtZnBQtdvnx` |

### Repository Layout

```
instruction-introspection/
├── Anchor.toml          # Unified workspace config (both programs)
├── Cargo.toml           # Rust workspace manifest
├── package.json         # Node dependencies (tests)
├── programs/
│   ├── burn-amm/        # Burn-gated AMM redemption vault
│   │   └── src/lib.rs
│   └── dice-bet/        # Probabilistic settlement engine
│       └── src/lib.rs
├── tests/
│   ├── burn-amm.ts      # Vault test suite (6 tests)
│   └── dice-bet.ts      # Settlement engine test suite (7 tests)
└── README.md
```

---

## 🛠 Tech Stack

| Component | Version |
| --------- | ------- |
| **Rust** | `1.89` |
| **Anchor** | `0.32.1` |
| **Solana CLI** | `3.1.x` (Agave) |
| **Node.js** | `>= 18` |
| **Yarn** | `1.x` |

---

## 💻 Local Testnet Quickstart

This is a single Anchor workspace — one command builds and tests both programs:

```bash
# Install dependencies
yarn install

# Build both programs, spin up local validator, and run all tests
anchor test
```

### Test Coverage

| Program | Tests | Coverage |
| ------- | ----- | -------- |
| `dice-bet` | 7 | All instructions + introspection failure modes |
| `burn-amm` | 6 | All instructions + introspection failure modes |

---

## 👤 Author

**Mann Shah**

---

*Built on Solana. Powered by instruction introspection.*
