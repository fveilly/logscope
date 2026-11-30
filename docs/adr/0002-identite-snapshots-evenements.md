# ADR-0002 — Identité des snapshots et des événements

- Statut : Accepté
- Date : 2026-11-30
- Spec : sections 4.1, 4.2, 6.3, 10.2, 10.3

## Contexte

Les preuves citées par l'assistant doivent rester résolubles entre deux invocations CLI sans état, entre processus (wrapper, MCP), après redémarrage et après une évolution du parser. Un identifiant « snapshot + ordinal » change dès que le regroupement multiligne change ; un identifiant qualifié par source (`s1:e420`) n'a pas de sens hors d'une session.

## Décision

- **Snapshot** : empreinte BLAKE3 du contenu décodé ; identifiant public = 12 premiers caractères hexadécimaux, allongé en cas de collision dans le registre.
- **Événement** : `<snapshot>:<offset d'octet du début>[.<segment>]`, par exemple `9f2c41ab07d3:1048576`. Le segment n'apparaît que pour un événement trop long découpé.
- L'ordinal reste un détail interne de l'index.
- Une référence dont l'offset ne correspond plus à un début d'événement donne `EVENT_NOT_FOUND` ; un préfixe de snapshot qui ne correspond pas au fichier donne `SOURCE_CHANGED`. Jamais de résolution approximative.
- Pour un fichier externe, une clé rapide (taille, mtime, inode/file-id) évite de recalculer l'empreinte ; elle n'est jamais une preuve d'identité.

## Conséquences

- Les identifiants sont stables entre versions de parser et entre configurations, et lisibles par un humain (l'offset permet un `dd`/`tail -c`).
- Le calcul d'empreinte coûte une lecture complète (BLAKE3 : de l'ordre de la seconde pour 1 GiB) ; il est mis en cache par la clé rapide.
- Les tests M1 vérifient l'égalité des IDs entre deux exécutions et deux configurations de parser.

## Alternatives écartées

- Ordinal d'événement : instable entre versions de parser.
- Numéro de ligne : ambigu avec CRLF, lignes vides et messages multilignes, et coûteux à résoudre sans index.
- UUID aléatoire : non reproductible, interdit la vérification sans état.
