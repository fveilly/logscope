# Architecture Decision Records

Chaque décision structurante est consignée ici. Un ADR n'est jamais réécrit après acceptation : on en crée un nouveau qui le remplace (`Remplacé par ADR-XXXX`).

| ADR | Titre | Statut |
|---|---|---|
| [0001](0001-separation-des-responsabilites.md) | Séparation source / format / profil / index / client et découpage en crates | Accepté |
| [0002](0002-identite-snapshots-evenements.md) | Identité des snapshots et des événements | Accepté |
| [0003](0003-representation-du-temps.md) | Représentation du temps et bibliothèque de dates | Accepté |
| [0004](0004-limites-et-budgets-de-sortie.md) | Limites de ressources et budgets de sortie | Accepté |
| [0005](0005-confidentialite-et-redaction.md) | Confidentialité, redaction et données locales | Accepté |
| [0006](0006-registre-sqlite.md) | Registre interprocessus SQLite | Accepté |
| [0007](0007-plateformes-linux-first.md) | Plateformes : Linux d'abord, Windows en M6.2 | Accepté |
| [0008](0008-toolchain-msrv-dependances.md) | Toolchain, MSRV et politique de dépendances | Accepté |

## Modèle

```markdown
# ADR-NNNN — Titre

- Statut : Proposé | Accepté | Remplacé par ADR-XXXX
- Date : AAAA-MM-JJ
- Spec : sections concernées de docs/LogScope-Technical-Design-v0.3.md

## Contexte
## Décision
## Conséquences
## Alternatives écartées
```
