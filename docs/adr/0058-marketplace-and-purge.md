# ADR-0058: Marketplace distribution, uninstall and `logscope purge` (M13)

- Status: Accepted
- Date: 2026-12-07
- Spec: sections 10.3, 11.1, 16 (M13), 18 (license and distribution); ADR-0005, ADR-0015, ADR-0054, ADR-0057

## Context

The second M13 distribution item asks for "Claude Code distribution through a private or public marketplace depending on the decision; uninstall and purge procedure". Until now:

- **Plugin:** it was loaded with `claude --plugin-dir <archive>/plugin`, and this had to be repeated for every session.
- **Purge:** there were partial purges (`captures purge`, `cache purge`, `live purge ID`), but no single way to remove everything LogScope stores before an uninstall.

The Claude Code documentation (code.claude.com, plugin marketplaces, CLI and loading references, read on 2026-12-07) describes a marketplace as follows:

- A Git repository with `.claude-plugin/marketplace.json` at its root.
- Required fields: `name`, `owner.name`, and `plugins`, each entry with `name` and `source`.
- A relative source such as `./plugin` works when the marketplace is added from GitHub or Git.
- Private repositories are cloned with the machine's existing Git credentials.
- Teams declare the marketplace in `extraKnownMarketplaces`.
- When `plugin.json` has a version, it wins over the entry's, and users stay on it until it changes.

## Decision

### The repository is the marketplace

- **The manifest:** `.claude-plugin/marketplace.json` names the marketplace `logscope`; this name is not reserved. It holds one entry, `logscope`, with source `./plugin`, a description saying the binary must be on `PATH`, and the license.
  - The entry has no version: `plugin/.claude-plugin/plugin.json` carries it. A release tag must match it (ADR-0057), and Claude Code offers an update when it changes.
- **Installation:** `claude plugin marketplace add thehiddenworkshop/logscope`, then `claude plugin install logscope@logscope`. The slash-command and team settings forms are in `plugin/README.md`.
- **Private or public is not decided here:** the same file serves both, since the repository's visibility decides who can add it. A private repository needs the users' Git credentials; Claude Code never asks for them.
- **The binary is not in the marketplace:** the plugin starts `logscope mcp` from `PATH`. It still comes from a release archive (checksums, SBOM, notices; ADR-0057) or from source. Shipping it in the plugin would put a binary in Git, or need a source that runs a download, against "no unrequested network access".

### `logscope purge`

**Without `--yes`**, it lists what it would remove, with sizes, and removes nothing. **With `--yes`**, it removes those entries.

**What it removes:** only the entries LogScope creates in its state directory:

- `registry.sqlite3`, and its `-wal`, `-shm` and `-journal` files;
- `redaction.salt` and `trusted-formats.json`;
- the `captures/`, `index/` and `live/` directories.

Then it removes the directory itself if nothing else is in it. Any other file is kept and listed. `LOGSCOPE_HOME` may point at a directory the user shares with other files, so the state directory is never removed as a whole.

**What it leaves:** it does not follow links. It leaves everything the user wrote, and names it:

- the configuration, with `formats/` and `profiles/`;
- the projects' `.logscope/` directories;
- permission rules in Claude Code settings.

**Order with other processes:**

- **Live sessions:** it refuses while one runs (exit 10, with the session ids), because the collector would keep writing.
- **Claude Code:** the procedure says to quit it first. On Windows an open registry cannot be removed, and the error says to quit the other processes and run the command again.
- **Configuration:** it runs before the configuration is loaded, so a broken `config.toml` does not block it.
- **Output:** the result is in text or JSON (`--json`).

### Uninstall procedure

The procedure is in `plugin/README.md`:

1. stop live sessions and quit Claude Code;
2. run `logscope purge`, then `logscope purge --yes`;
3. run `claude plugin uninstall logscope@logscope` and `claude plugin marketplace remove logscope`. Removing the marketplace deletes Claude Code's cached copy at once; after an uninstall alone, Claude Code removes it later;
4. remove the binary and the Windows `Path` entry;
5. remove, by hand, what the user wrote.

## Consequences

- **Tests:**
  - `plugin_layout.rs`: the marketplace file is valid, its entry points to `./plugin` with the plugin's name, and it has no version.
  - `purge.rs`: on a state directory filled by a real capture, an index and a live session:
    - the listing removes nothing;
    - a running session blocks the purge;
    - `--yes` keeps a foreign file;
    - the directory goes once only LogScope's entries were there;
    - a broken configuration does not block the purge, and the configuration itself stays.
- **`claude plugin validate`** was not run: Claude Code is not installed on the development machine. It belongs to the plugin validation on the declared client versions (M13 acceptance).

## Rejected alternatives

- **A separate marketplace repository:** another repository to keep in step with the plugin, for no gain while there is one plugin.
- **A version in the marketplace entry:** `plugin.json` wins at installation, and two versions in two files can disagree.
- **`purge` removing the whole state directory:** `LOGSCOPE_HOME` may be a directory the user also uses.
- **`purge` removing the configuration:** it is written by the user, and may be shared or versioned elsewhere. It is named, not removed.
- **Removing without a listing first:** the removal cannot be undone. The listing is the default, and `--yes` is explicit.
