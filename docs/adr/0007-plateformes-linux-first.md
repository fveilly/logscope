# ADR-0007 — Plateformes : Linux d'abord, Windows en M6.2

- Statut : Accepté
- Date : 2026-11-30
- Spec : sections 3.2, 11.4, 15.4, 16 (M6.2)

## Contexte

Décision du propriétaire : le projet est Linux d'abord, puis le support Windows est ajouté. La capture de processus est la partie la plus dépendante de l'OS (argv, groupes de processus, `.bat`/`.cmd`, Job Objects). L'environnement de développement actuel du propriétaire est Windows 11 sans WSL.

## Décision

- Linux x86_64/aarch64 est la plateforme de référence du MVP 0.1 : tests complets, benchmarks de référence, packaging.
- Windows x86_64 est ajouté en M6.2 (release 0.2) : capture de processus, ACL, hooks PowerShell, packaging.
- Portabilité dès M0 : `model`, `core`, `registry`, `cli` et `mcp` n'utilisent pas d'API Unix hors de modules `#[cfg(unix)]` isolés derrière une interface `platform` ; la CI vérifie la compilation et clippy pour Windows à chaque PR.
- Les données produites sous Windows (CRLF, chemins `C:\`) sont lisibles sur Linux dès le MVP.
- macOS : non ciblé, décision reportée (spec section 18).

## Conséquences

- Développement local sous Windows : le code et les tests indépendants de l'OS tournent nativement ; les tests et benchmarks de référence Linux tournent en CI, ou localement après installation de WSL2.
- Les mesures de M0 prises sous Windows sont étiquetées « non-reference ».

## Alternatives écartées

- Parité Linux/Windows dès le MVP : double l'effort de M5.1 et M6.1 avant d'avoir validé la valeur du produit (M3.5).
