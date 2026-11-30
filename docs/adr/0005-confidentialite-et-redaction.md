# ADR-0005 — Confidentialité, redaction et données locales

- Statut : Accepté
- Date : 2026-11-30
- Spec : sections 1.3, 14, 14.1

## Contexte

Les logs et sorties de commandes contiennent des secrets (tokens, cookies, clés de licence), des données personnelles et des instructions potentiellement malveillantes (injection de prompt). Tout ce que LogScope remet au client IA peut être transmis au fournisseur de ce client.

## Décision

- Local-first : aucune télémétrie, aucun appel réseau implicite, aucun LLM externe.
- **Redaction par défaut dans `render`**, donc pour toute sortie destinée au modèle : réponses MCP, sorties `text`/`json` de la CLI, aperçu de `logscope run`, sorties des hooks. Couverture minimale dès M3 : `Authorization`, cookies, JWT, secrets de requête ; étendue en M5 (règles projet, substitutions stables, identifiants DRM).
- Désactiver la redaction exige une politique dans le fichier de configuration local ; une option de ligne de commande ne suffit pas, puisqu'un assistant pourrait l'ajouter lui-même.
- Le contenu des logs est une donnée non fiable : il ne déclenche jamais une commande, ne modifie ni profil ni budget, et les erreurs n'incluent jamais automatiquement une ligne brute.
- Données locales (spool, index, registre) dans un répertoire d'état privé par utilisateur (permissions 0700 sous Linux, ACL privées sous Windows en M6.2), avec quotas, rétention et purge explicite. Aucune promesse d'effacement physique.
- Les hooks ne sont pas une frontière de confidentialité : la sortie native peut avoir été enregistrée par le client avant eux. La documentation le dit explicitement.

## Conséquences

- Les tests de fuite (M3 puis M5) couvrent la CLI autant que le MCP.
- Le corpus public ne contient que des données synthétiques ; les captures réelles anonymisées restent hors dépôt.

## Alternatives écartées

- Redaction uniquement en sortie MCP (spec v0.2) : la CLI et l'aperçu de `run` atteignent aussi le modèle via Bash.
