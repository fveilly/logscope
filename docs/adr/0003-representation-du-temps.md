# ADR-0003 — Représentation du temps et bibliothèque de dates

- Statut : Accepté (révisable avant la fin de M1 si un spike la contredit)
- Date : 2026-11-30
- Spec : sections 4.1, 4.2, 6.2

## Contexte

Les logs mélangent temps absolus (JSON ISO 8601), temps partiels (logcat `MM-DD HH:MM:SS.mmm` sans année ni fuseau), temps relatifs (monotonic, PTS média) et absence de temps. L'index temporel doit pouvoir trier et filtrer chacun dans son domaine d'horloge sans inventer d'année ni de fuseau.

## Décision

- Représentation centrale propre à LogScope, indépendante de toute bibliothèque :
  - `Absolute { unix_nanos: i64 }` (UTC, couvre 1677–2262) ;
  - `Partial(PartialTime)` : nanosecondes depuis le 1er janvier 00:00 d'une année bissextile de référence (pour accepter le 29 février), compteur `rollover` incrémenté à chaque retour décembre → janvier détecté, horloge, présence de la date, décalage UTC seulement s'il est connu ;
  - `Relative { nanos: i64, clock }` et `Unknown`.
- Clé d'ordre d'un temps partiel : `(clock, rollover, within_year_nanos)`.
- La détection de rollover distingue un vrai changement d'année (retour arrière de plusieurs mois) d'un désordre local entre buffers logcat (seuil configurable, défaut proposé : 30 jours).
- Bibliothèque de dates : **`jiff` 1.x** pour le parsing ISO 8601/RFC 3339, les fuseaux et l'affichage. Elle est maintenue, en pur Rust, gère correctement les fuseaux et est déjà une dépendance transitive de `rmcp` 3.x.
- Les parsers chauds (logcat) parsent les champs numériques à la main, sans passer par `jiff`, pour la performance.

## Conséquences

- Aucune année ni fuseau n'est inventé ; la conversion `Partial` → `Absolute` est une transformation déclarée, alimentée par des métadonnées utilisateur et signalée dans les résultats.
- Les fenêtres temporelles et histogrammes fonctionnent sur un logcat sans année.
- La version exacte de `jiff` est verrouillée dans `Cargo.lock` en M1.

## Alternatives écartées

- Conserver la chaîne d'origine (`StringId`) comme en v0.2 : non ordonnable, empêche l'index temporel.
- `chrono` : avis de sécurité RUSTSEC-2026-0543 signalé par `rmcp`, gestion des fuseaux moins rigoureuse.
- `time` : viable, mais moins complet pour les fuseaux IANA et sans bénéfice de dépendance partagée.
- `i128` : double la taille de la colonne temps pour une plage inutile.
