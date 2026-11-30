# Baseline M0 — Windows (non-reference)

- Date : 2026-11-30
- Jalon : M0
- Statut : **non-reference** (la plateforme de référence est Linux, ADR-0007). Ces chiffres sont des ordres de grandeur et ne valident aucune cible de la spec section 15.3.
- Machine : AMD Ryzen 7 7800X3D, 63 GiB RAM, Samsung SSD 990 PRO 4 To, Windows 11 Home (build 26200)
- Toolchain : Rust 1.100.1 (`stable-x86_64-pc-windows-msvc`), build `--release`
- Outils : GNU grep 3.0 (fourni avec Git for Windows), ripgrep 14.1.1
- Corpus : empreintes `corpus/checksums.sha256` du 2026-11-30 ; bruit 100 MiB généré par la même version de l'outil
- Données brutes : [grep](data/2026-11-30-m0-windows-baseline-grep.json), [commandes](data/2026-11-30-m0-windows-baseline-commands.json)

## 1. Rappel des preuves avec des requêtes grep naïves

Pour chaque incident, union de toutes les requêtes naïves (chaque sortie tronquée séparément à 30 000 caractères). Les résultats de ripgrep sont identiques à ceux de grep.

| Incident | Requêtes | Sortie totale | Tokens grossiers | Preuves essentielles | Trouvées | Dans la fenêtre |
|---|---:|---:|---:|---:|---:|---:|
| i01 gel vidéo (position média) | 2 | 181 735 o | 45 434 | 5 | 5 | 3 |
| i02 renouvellement DRM | 2 | 2 104 o | 526 | 3 | 3 | 3 |
| i03 tag vendor inconnu (HDCP) | 3 | 322 621 o | 80 656 | 4 | 3 | 2 |
| i04 HbbTV, cause en INFO | 3 | 1 082 o | 271 | 3 | 2 | 2 |
| i05 inconclusif (capture tardive) | 3 | 34 812 o | 8 703 | 2 | 1 | 1 |
| i06 JSONL, pool saturé | 3 | 813 786 o | 203 447 | 2 | 1 | 1 |
| **Total** | 16 | 1 356 140 o | 339 037 | **19** | **15 (79 %)** | **12 (63 %)** |

Lecture :

- Les requêtes larges (`buffer`, `display`, `orders`) ramènent des centaines de kilo-octets : la preuve est présente, mais au-delà de la fenêtre utile. Pour i01, les 5 preuves sont trouvées, mais seulement 3 sont visibles après troncature, pour environ 45 000 tokens grossiers.
- Les causes formulées autrement que le symptôme échappent aux requêtes naïves : la mise à jour de liste de chaînes ignorée (i04, en INFO), le rechargement de configuration (i06), le premier échec HDCP (i03, tag vendor inconnu, niveau WARN).
- Les requêtes précises (`ERROR_UNKNOWN_CHANNEL`, `drm|widevine|license`) sont économiques mais ne trouvent que le symptôme ou une partie de la chaîne causale.

Ce sont les deux effets que LogScope doit battre en M3.5 : trouver la cause même quand elle n'est pas formulée comme le symptôme, et rester sous un budget borné.

## 2. Performance de recherche (médiane de 5 exécutions, cache chaud)

| Fichier | Requête | grep | ripgrep |
|---|---|---:|---:|
| 10 MiB | `Waiting for key` | 22,4 ms | 33,4 ms |
| 10 MiB | `freeze\|stall\|buffering\|timeout` | 25,5 ms | 36,1 ms |
| 10 MiB | ` E [A-Za-z_]+ *:` | 30,8 ms | 34,2 ms |
| 100 MiB | `Waiting for key` | 116,7 ms | 69,7 ms |
| 100 MiB | `freeze\|stall\|buffering\|timeout` | 142,6 ms | 97,4 ms |
| 100 MiB | ` E [A-Za-z_]+ *:` | 196,4 ms | 73,8 ms |

Options : `-c -i -E` (grep) et `-c -i -e` (ripgrep). Sur 10 MiB, le coût de démarrage des processus sous Windows domine. Ces durées fixent l'ordre de grandeur à respecter pour une requête indexée (spec section 15.3 : p95 <= 500 ms pour une requête sélective, <= 10 s pour une recherche globale sur 1 GiB).

## 3. Commandes natives (médiane de 3 exécutions)

| Cas | Code | stdout | stderr | Natif | Redirection + `grep -c` |
|---|---:|---:|---:|---:|---:|
| small-exit-0 | 0 | 36 o | 20 o | 5,3 ms | 17,4 ms |
| exit-3 | 3 | 36 o | 20 o | 4,7 ms | 17,2 ms |
| interleave-10k | 0 | 44 445 o | 44 445 o | 20,3 ms | 30,5 ms |
| flood-stdout-40mib | 0 | 41 943 040 o | 0 | 482,6 ms | 1 202,2 ms |
| flood-both-8mib | 0 | 8 388 608 o | 8 388 608 o | 189,3 ms | 257,5 ms |
| stderr-only-info | 0 | 0 | 142 179 o | 26,4 ms | 24,3 ms |
| failing-test | 101 | 429 o | 42 o | 7,7 ms | 17,4 ms |
| binary-1mib | 0 | 1 048 576 o | 0 | 6,7 ms | 19,5 ms |

Les sorties de `fixture-cmd` sont déterministes ; leurs empreintes SHA-256 sont figées dans `tools/fixture-cmd/expected-sha256.txt`. En M5.1, une capture `logscope run` devra reproduire ces octets exactement, avec le même code de sortie, et son surcoût sera comparé à la colonne « Natif ».

## Limites

- Plateforme non de référence ; à refaire sous Linux (CI ou WSL2) pour toute comparaison de cibles.
- Le comportement réel de l'outil Bash de Claude Code (troncature, externalisation des grosses sorties) n'est pas mesuré ici ; il le sera dans le spike hooks puis en M3.5.
- Requêtes naïves écrites par l'auteur des scénarios (biais connu, voir docs/benchmarks.md).
