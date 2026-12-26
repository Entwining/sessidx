# Install Sessidx

Sessidx supports only Apple Silicon macOS. These steps use Homebrew. You can also [build it from source](#build-from-source).

1. Install the program:

   ```sh
   brew install entwining/tap/sessidx
   ```

2. Build the index. A long history takes several minutes. If the command is cut off, run it again and it continues from the files it finished:

   ```sh
   sessidx index
   ```

3. Link the skill, which tells Claude Code, Codex, and Pi when to use Sessidx and how to read its results. An agent needs it only once, so leave this out if yours has it as a [plugin or package](#other-ways-to-install-the-skill):

   ```sh
   sessidx skill install
   ```

4. Check that this lists your newest sessions. If its first line says `INCOMPLETE`, it also says what to do:

   ```sh
   sessidx search
   ```

Start a new agent session to load the skill.

## Updates

```sh
brew upgrade sessidx
```

This updates the program and the linked skill together. Sessidx never updates itself.

When the index tables change, queries ask you to run `sessidx index`. Use your usual options and leave [existing packs](cli.md#reading-archived-sessions) in place. You can upgrade directly from 0.0.28 or 0.0.29 and Sessidx may [reuse rows for unchanged logs](cli.md#refresh). A rebuild can take as long as the first index.

Nothing runs in the background. Each query refreshes the index with a two-second budget. After a change to how Sessidx reads logs, answers stay incomplete until it catches up. `sessidx index` finishes the work without that time limit.

## Where it looks

Sessidx finds each supported agent's sessions in their [default directories](cli.md#sources-and-database), and the log of [commands you type](cli.md#typed-commands) if a shell hook writes one. If yours are elsewhere, pass `--root SOURCE=PATH` for each, because `--root` replaces every default.

## Keep history searchable

Keep your original logs and hold off on `sessidx archive pack` while we evaluate changes to how it writes packs. Once an agent deletes a session, Sessidx needs a readable archived copy to find it. The archive excludes Antigravity CLI and OpenCode 2 sessions.

To keep Claude Code transcripts longer, raise [`cleanupPeriodDays`](https://code.claude.com/docs/en/claude-directory#cleaned-up-automatically) from its default of 30 days. Transcripts of sessions you started in Claude Desktop or Cowork, or most recently continued there, are kept at any age by default.

Keep all existing packs under their original names. A session can have files in several packs. Use the current release to [restore a session](cli.md#pack-verify-restore) with `sessidx archive restore SESSION_ID --to DIR`. Choose an empty directory outside the agents' session directories. Packs and restored files are unredacted, so keep both private. The agent cannot resume a session from files that omit signatures or encrypted reasoning.

## Build from source

You need Rust at or above the `rust-version` in [Cargo.toml](../Cargo.toml). Bundled SQLite needs a C compiler, provided by the Xcode Command Line Tools.

```sh
cargo install --locked --git https://github.com/Entwining/sessidx --root ~/.local
```

This installs `~/.local/bin/sessidx`; put that directory on `PATH`. From a checkout, use `--path .` instead of `--git`.

Then run `sessidx index`. A source build does not include the skill, so `sessidx skill install` fails; install it [as a plugin or package](#other-ways-to-install-the-skill). To update, run the `cargo install` command again.

## Other ways to install the skill

Use these if you built from source, or prefer your agent's own package manager. Give each agent one copy, because an agent that finds two may load the older one. The skill does not include the program, which must be on `PATH`.

### Claude Code

```sh
claude plugin install sessidx --marketplace Entwining/sessidx
```

Claude Code does not update plugins from third-party marketplaces by default. To enable updates, run `/plugin` in a session. Select `entwining` on the Marketplaces tab and choose Enable auto-update. Otherwise run `claude plugin update sessidx@entwining`.

### Codex

```sh
codex plugin marketplace add Entwining/sessidx
codex plugin add sessidx@entwining
```

Codex updates the plugin when it starts.

### Pi

```sh
pi install git:github.com/Entwining/sessidx
```

Update it with `pi update git:github.com/Entwining/sessidx`.

## Uninstall

```sh
rm -f ~/.agents/skills/sessidx ~/.claude/skills/sessidx
brew uninstall sessidx
```

The first command removes the links that `sessidx skill install` made. Remove a plugin or package with the agent you installed it in, and a source build with `cargo uninstall --root ~/.local sessidx`. The index stays in `~/.cache/sessidx` until you delete it, and any [archive](cli.md#archive) in `~/.local/share/sessidx`.
