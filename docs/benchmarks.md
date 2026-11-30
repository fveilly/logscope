# Benchmarks : méthode et format des rapports

Ce document fixe la façon de produire et publier les mesures de LogScope (spec sections 15.2, 15.2.1 et 15.3). Aucune mesure n'est publiée sans les données brutes et la description de la machine.

## Machine de référence

- Plateforme de référence : **Linux** x86_64 (ADR-0007). Les mesures prises ailleurs sont étiquetées `non-reference` et ne valident aucune cible de la section 15.3.
- Chaque rapport indique : CPU, RAM, stockage, OS et noyau, toolchain Rust, versions des outils comparés, état du cache (chaud/froid), nombre de répétitions.
- La machine de référence Linux reste à désigner (CI ou poste dédié) ; tant qu'elle ne l'est pas, les chiffres servent d'ordre de grandeur.

## Corpus

- Généré de façon déterministe par `logscope-corpus` (`tools/logscope-corpus`). Les empreintes du jeu de référence sont versionnées dans `corpus/checksums.sha256` et vérifiées en CI (`logscope-corpus verify`).
- `corpus/generated/logs/` : ce qui peut être fourni au système évalué.
- `corpus/generated/annotations/` : question, cause attendue, alternatives, composants pertinents et leurres, preuves localisées (ligne, offset, rôle). **Jamais fournies au système évalué.**
- Bruit de performance : `noise/noise-<N>mib.log` (logcat threadtime synthétique, lignes complètes, au plus N MiB).
- Rôles des preuves : `essential` (comptée dans l'evidence recall), `supporting`, `consequence`, `distractor`.

### Limites connues du corpus M0

- Six incidents synthétiques écrits par l'auteur des requêtes naïves : biais de conception assumé. Les cibles de qualité restent indicatives tant que les conditions de la spec section 15.1 ne sont pas remplies (au moins 25 incidents, au moins 30 % réels anonymisés, jeu de validation séparé).
- Le bruit est stationnaire (pas de changement de régime) ; les anomalies d'activité seront couvertes en M7.

## Baselines

| Baseline | Commande | Mesure |
|---|---|---|
| grep / ripgrep : performance | `logscope-corpus baseline-grep` | Durée médiane, min et max de `-c -i -E` sur le bruit de 10 et 100 MiB, après une exécution de chauffe |
| grep / ripgrep : rappel | idem | Pour chaque requête naïve d'un incident : lignes, octets, tokens grossiers (octets/4), preuves essentielles trouvées, et trouvées dans une fenêtre de 30 000 caractères ; puis l'union par incident |
| Commandes | `logscope-corpus baseline-commands` | Exécution native des fixtures `fixture-cmd` : code de sortie, octets stdout/stderr, durée ; variante redirection vers fichier puis `grep -c` |

Les requêtes naïves sont dérivées du seul libellé de la question (champ `naive_queries` des annotations). La fenêtre de 30 000 caractères approxime la troncature de sortie de l'outil Bash de Claude Code ; ce n'est pas une mesure du client. Les « tokens grossiers » (octets/4) ne sont pas une mesure de tokenizer.

## Format des rapports

- Données brutes JSON : `docs/benchmarks/data/<date>-<jalon>-<plateforme>-<baseline>.json` (champ `schema_version`).
- Rapport lisible : `docs/benchmarks/<date>-<jalon>-<plateforme>-baseline.md`, avec machine, commandes exactes, tableaux, interprétation et limites.
- Une mesure de performance n'est comparée qu'à une mesure de même machine, même toolchain et même corpus (empreintes identiques).

## Reproduire

```bash
cargo build --release -p logscope-corpus -p fixture-cmd
./target/release/logscope-corpus generate --noise-mib 100
./target/release/logscope-corpus baseline-grep --grep "$(command -v grep)" --rg "$(command -v rg)" --runs 5 --machine "<description>"
./target/release/logscope-corpus baseline-commands --fixture ./target/release/fixture-cmd --grep "$(command -v grep)" --runs 3 --machine "<description>"
```
