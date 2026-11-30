# ADR-0001 — Séparation source / format / profil / index / client et découpage en crates

- Statut : Accepté
- Date : 2026-11-30
- Spec : sections 2, 3.1, 5

## Contexte

Le terme « backend » recouvre cinq responsabilités distinctes : acquisition des octets (source), parsing (format), connaissances métier (profil), stockage et recherche (index), exposition (client CLI/MCP/hooks). Les fusionner rendrait le moteur dépendant d'Android et dupliquerait la logique de classement dans les adaptateurs.

## Décision

- Cinq contrats séparés : `LogSource`, `FormatBackend`/`EventParser`, profils déclaratifs, `store` interne, adaptateurs clients.
- Workspace initial de six crates :
  - `logscope-model` : types partagés, sans dépendance lourde ;
  - `logscope-core` : modules `ingest`, `formats`, `store`, `engine`, `profiles`, `render` ;
  - `logscope-registry` : registre persistant interprocessus (ADR-0006) ;
  - `logscope-process` : exécution explicite et capture (`logscope run`) ;
  - `logscope-cli`, `logscope-mcp` : adaptateurs.
- Les frontières à l'intérieur de `logscope-core` sont imposées par la visibilité (`pub(crate)`) ; un module devient une crate lorsque compilation, publication ou dépendance lourde le justifient.
- `render` est l'unique chemin de sortie vers un client : budget, redaction et sérialisation y sont appliqués une seule fois pour la CLI, le MCP et les hooks.
- Outils hors produit sous `tools/` (`logscope-corpus`, `fixture-cmd`) : ils ne sont jamais dépendances des crates produit.

## Conséquences

- Aucune logique Android dans `model`, `store`, `engine` (vérifié par revue et par les tests multiformats de M2/M3).
- Ajouter un format = enregistrer un backend, sans toucher au classement ni aux outils MCP.
- Les crates squelettes de M0 ne déclarent volontairement aucune API : les interfaces arrivent en M1 avec leurs tests.

## Alternatives écartées

- Neuf crates dès le départ (spec v0.2) : coût de compilation et de maintenance sans bénéfice avant M10.
- Un seul crate : frontières non vérifiables, risque de fuite de types de stockage vers les parsers et le MCP.
