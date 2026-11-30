# LogScope

Moteur local d'investigation de logs et de sorties de commandes, conçu pour les assistants IA : il trouve les preuves pertinentes dans des volumes qui ne tiennent pas dans un contexte, sous un budget de sortie borné et avec une traçabilité systématique vers les lignes originales.

**Statut : M1 terminé.** Modèle canonique, snapshots BLAKE3, découpage sans perte, registry de formats avec backend texte générique, stockage minimal en mémoire et registre SQLite interprocessus. Pas encore de format structuré (M2), d'index ni de commandes d'analyse (M3). Spécification de référence : [docs/LogScope-Technical-Design-v0.3.md](docs/LogScope-Technical-Design-v0.3.md).

## Organisation

```text
crates/
  logscope-model/      IDs, temps, événements, erreurs, manifestes de capture
  logscope-core/       ingest (snapshots, framing, pipeline), formats, store ; engine/render en M3
  logscope-registry/   registre SQLite : investigations, captures, budget
  logscope-process/    `logscope run`, capture de commandes (M5.1)
  logscope-cli/        binaire `logscope`
  logscope-mcp/        serveur MCP stdio (M0 : outil `ping` uniquement)
tools/
  logscope-corpus/     corpus d'incidents déterministe et baselines
  fixture-cmd/         commandes déterministes pour les tests de capture
  hook-probe/          sonde du spike hooks Claude Code
corpus/checksums.sha256  empreintes du corpus de référence
docs/adr/              décisions d'architecture
docs/benchmarks*       méthode et rapports de mesure
spikes/hooks/          protocole du spike hooks
```

## Plateformes

Linux d'abord (référence du MVP), support Windows en M6.2 ([ADR-0007](docs/adr/0007-plateformes-linux-first.md)). Le code reste portable ; la CI vérifie la compilation Windows à chaque PR.

## Développer

La toolchain est figée dans `rust-toolchain.toml` (Rust 1.100.1) ; la MSRV est 1.89 ([ADR-0008](docs/adr/0008-toolchain-msrv-dependances.md)).

```bash
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
cargo run --release -p logscope-corpus -- verify
```

Sous Windows, si l'hôte rustup par défaut est `windows-gnu` et que vous utilisez MSVC, sélectionnez la toolchain explicitement :

```powershell
$env:RUSTUP_TOOLCHAIN = "stable-x86_64-pc-windows-msvc"
```

### Corpus et baselines

```bash
cargo run --release -p logscope-corpus -- generate --noise-mib 100
```

Les logs générés vont dans `corpus/generated/logs/` et les annotations, qui ne doivent jamais être fournies au système évalué, dans `corpus/generated/annotations/`. Voir [docs/benchmarks.md](docs/benchmarks.md).

### Serveur MCP

```bash
cargo run -p logscope-cli -- mcp
```

stdout est réservé au protocole ; les diagnostics vont sur stderr (`LOGSCOPE_LOG=info`).

## Licence

À choisir par le propriétaire du projet (spec section 18). Aucune licence n'est accordée pour le moment.
