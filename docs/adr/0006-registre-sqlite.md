# ADR-0006 — Registre interprocessus SQLite

- Statut : Accepté
- Date : 2026-11-30
- Spec : sections 9.3, 11.6

## Contexte

Le serveur MCP stdio, `logscope run`, les hooks et la CLI sont des processus indépendants qui doivent partager investigations, captures, associations et un budget débité atomiquement. Un serveur MCP stdio ne reçoit pas le `session_id` de Claude Code (vérifié dans la référence des hooks le 2026-11-30).

## Décision

- Registre SQLite (`rusqlite`, feature `bundled`) dans le répertoire d'état privé, mode WAL, `busy_timeout`, transactions courtes, schéma versionné avec migrations.
- Contenu : investigations, captures et manifestes, snapshots et index connus, associations (session hôte ↔ capture, à des fins d'audit), grand livre de budget, historique `seen`.
- Les octets capturés et les index restent dans des fichiers ; la base ne contient que des métadonnées.
- Identifiants imprévisibles (au moins 64 bits d'aléa), préfixés (`inv_`, `cap_`).
- Rattachement d'une capture à une investigation : explicite par `capture_id` ; même projet et même utilisateur exigés.

## Conséquences

- Introduit dès M1 (et non en M5.1) : l'investigation est un objet persistant, la session MCP un simple handle.
- `libsqlite3-sys` compile SQLite en C : la vérification croisée Linux depuis Windows (`cargo check --target`) exigera un compilateur C pour la cible, ou sera faite uniquement en CI Linux. Point à traiter en M1.
- Tests de concurrence multiprocessus obligatoires en M1, sous Linux puis Windows (M6.2).

## Alternatives écartées

- Manifestes JSON atomiques et verrous de fichiers : sémantique de verrouillage différente selon l'OS, réservation de budget atomique difficile.
- Daemon local : processus supplémentaire à superviser, surface réseau ou IPC à sécuriser.
