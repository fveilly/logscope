# Spike hooks Claude Code (M0)

Objectif (spec section 16, M0) : vérifier sur une version réelle de Claude Code ce que la documentation affirme sur les hooks, avant de concevoir le mode transparent (M6.1). Plateforme de référence : Linux, outil `Bash`. Windows et l'outil `PowerShell` sont relevés à titre d'information pour M6.2.

## Hypothèses à vérifier

Issues de la référence des hooks relue le 2026-11-30 (spec section 11.5).

| # | Hypothèse | Méthode | Résultat |
|---|---|---|---|
| H1 | Les hooks reçoivent `session_id`, `cwd`, `transcript_path`, `permission_mode`, `tool_use_id`, `tool_input` | Lire `out/events.jsonl` | à relever |
| H2 | `tool_input` Bash contient `command`, `description`, `timeout`, `run_in_background` | idem | à relever |
| H3 | `tool_response` Bash contient `stdout`, `stderr`, `interrupted`, `isImage` (et éventuellement d'autres champs) | idem | à relever |
| H4 | `updatedInput` en PreToolUse réécrit la commande exécutée | `echo LOGSCOPE_SPIKE_REWRITE` doit afficher `REWRITTEN_BY_HOOK` | à relever |
| H5 | Les règles de permission sont évaluées sur l'entrée réécrite | règle `deny` sur `echo REWRITTEN_BY_HOOK*` : la commande réécrite doit être refusée | à relever |
| H6 | `updatedToolOutput` en PostToolUse remplace la sortie vue par le modèle, pour Bash | `echo LOGSCOPE_SPIKE_REPLACE` : le modèle doit voir `[replaced by logscope hook-probe ...]` | à relever |
| H7 | Une valeur hors schéma est ignorée silencieusement | variante de la sonde retirant `interrupted` | à relever |
| H8 | `PostToolUseFailure` reçoit `error` et ne peut qu'ajouter du contexte | commande en échec (`exit 3`) | à relever |
| H9 | Sortie volumineuse : taille reçue par le hook vs sortie complète ; externalisation éventuelle par l'hôte | `fixture-cmd flood --bytes 41943040` | à relever |
| H10 | Interruption : contenu de `tool_response` après une commande interrompue | `fixture-cmd slow --lines 100` puis interruption | à relever |
| H11 | Un serveur MCP stdio ne reçoit pas de `session_id` ; `CLAUDE_PROJECT_DIR` est défini | journaliser l'environnement du serveur MCP | à relever |
| H12 | Ordre et conflits : deux hooks PreToolUse qui réécrivent la même entrée | deux sondes en parallèle | à relever |

## Mise en place

1. Compiler la sonde : `cargo build --release -p hook-probe -p fixture-cmd`.
2. Copier `settings.example.json` dans `.claude/settings.local.json` (non versionné), en remplaçant `ABSOLUTE_PATH_TO_REPO` par le chemin du dépôt.
3. Redémarrer la session Claude Code pour charger les hooks.
4. Lancer les commandes de test du tableau, puis relever `spikes/hooks/out/events.jsonl` (non versionné : il peut contenir des sorties de commandes).
5. Retirer la configuration à la fin du spike.

La sonde n'agit que sur les commandes contenant `LOGSCOPE_SPIKE_REWRITE` ou `LOGSCOPE_SPIKE_REPLACE`, ne prend aucune décision de permission et termine toujours avec le code 0. Elle journalise en revanche **toutes** les commandes Bash/PowerShell et leurs sorties tant qu'elle est active.

## Résultats

À compléter dans `spikes/hooks/RESULTS.md` : version de Claude Code, OS, outil (`Bash`/`PowerShell`), extrait anonymisé des entrées reçues, verdict par hypothèse, conséquences pour M6.1.
