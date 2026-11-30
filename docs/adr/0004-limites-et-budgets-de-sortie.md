# ADR-0004 — Limites de ressources et budgets de sortie

- Statut : Accepté (valeurs à calibrer en M5)
- Date : 2026-11-30
- Spec : sections 1.3, 9, 14

## Contexte

LogScope existe pour éviter qu'un volume non borné atteigne le contexte du modèle. Mais un arrêt dur en pleine investigation coûte plus cher qu'un léger dépassement signalé. Le moteur ne connaît pas le tokenizer du client.

## Décision

- **Par appel, strict** : cible 2 000 tokens estimés, plafond 4 000 tokens estimés **et** 16 KiB sérialisés, 100 événements par page. Le plafond d'octets est mesuré sur le rendu final (échappements et métadonnées compris) et ne dépend pas de l'estimateur.
- **Par investigation, souple** : 40 000 tokens estimés, avertissements à 50/80/100 %, bascule en mode `summary` au-delà. Plafond dur uniquement par configuration locale.
- Un appel d'outil ne peut jamais relever la politique ; seule la configuration locale le peut.
- Estimateur versionné (`conservative-v1`), méthode et version présentes dans chaque réponse ; aucune présentation comme mesure de facturation.
- Limites de ressources explicites (octets, événements, temps, regex compilées, profondeur JSON, sessions) ; tout dépassement produit une erreur typée ou un résultat partiel étiqueté, jamais une omission silencieuse.

## Conséquences

- Le module `render` porte seul ces règles (ADR-0001).
- Les éléments déjà transmis sont rendus comme références courtes, pas masqués (robustesse au compactage de conversation).
- La baseline M0 montre l'enjeu : sur l'incident i01, les requêtes grep naïves produisent 181 KB (environ 45 000 tokens grossiers) dont la moitié des preuves essentielles tombe hors d'une fenêtre de 30 000 caractères (docs/benchmarks/2026-11-30-m0-windows-baseline.md).

## Alternatives écartées

- Budget d'investigation dur à 12 000 tokens (spec v0.2) : environ six appels, arrêt prématuré probable.
- Limite en tokens seule : non garantie sans tokenizer exact.
