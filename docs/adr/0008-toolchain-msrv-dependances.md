# ADR-0008 — Toolchain, MSRV et politique de dépendances

- Statut : Accepté
- Date : 2026-11-30
- Spec : sections 3.2, 16 (M0)

## Contexte

La spec v0.3 prévoyait une MSRV >= 1.85 (édition 2024). Le SDK MCP officiel `rmcp` 3.12.0 déclare `rust-version = 1.88`. La reproductibilité exige une toolchain figée et aucune dépendance flottante.

## Décision

- **Toolchain de développement et de CI** figée dans `rust-toolchain.toml` : Rust **1.100.1** (stable du 2026-11-25), composants `rustfmt` et `clippy`.
- **MSRV : 1.88**, déclarée dans `[workspace.package] rust-version` et vérifiée par un job CI dédié (`cargo check` avec 1.88).
- Édition 2024, resolver 3.
- `rmcp` 3.12 sans fonctionnalités par défaut : `macros`, `server`, `transport-io` uniquement (évite `chrono`, cf. RUSTSEC-2026-0543 cité par `rmcp`).
- Dépendances : versions publiées sur crates.io uniquement, jamais de branche git ; `Cargo.lock` versionné ; une nouvelle dépendance lourde est justifiée dans la PR. Les crates à code C (`libsqlite3-sys`, `blake3` avec assembleur) sont acceptées mais leur impact sur la compilation croisée est documenté.
- Lints workspace : `unsafe_code = "deny"` (dérogation locale justifiée, par exemple pour `pre_exec` en M5.1), clippy `-D warnings` en CI.

## Conséquences

- Hôtes Windows dont l'hôte rustup par défaut est `windows-gnu` : `rust-toolchain.toml` sélectionne `1.100.1-x86_64-pc-windows-gnu`. Pour utiliser MSVC, définir `RUSTUP_TOOLCHAIN=1.100.1-x86_64-pc-windows-msvc` ou `stable-x86_64-pc-windows-msvc` (documenté dans le README).
- Toute montée de toolchain se fait par PR modifiant `rust-toolchain.toml` et cet ADR.

## Alternatives écartées

- Canal `stable` non figé : builds non reproductibles.
- MSRV 1.85 : incompatible avec `rmcp` 3.x.

## Amendement M1 (2026-11-30)

- **MSRV relevée à 1.89** : `rusqlite` 0.43 (registre, ADR-0006) déclare `rust-version = 1.89`. Garder 1.88 aurait imposé une version plus ancienne de `rusqlite` sans bénéfice concret, la toolchain de travail étant 1.100.1.
- **`blake3` avec la fonctionnalité `pure`** : implémentations Rust (intrinsics SIMD) sans C ni assembleur, donc aucun compilateur C requis pour l'empreinte des snapshots, y compris en vérification croisée.
- **`rusqlite` avec `bundled`** compile SQLite en C : la vérification croisée de la cible Linux depuis Windows (`cargo clippy --target x86_64-unknown-linux-gnu`) exclut `logscope-registry` faute de compilateur C croisé ; la CI Linux le compile nativement.
