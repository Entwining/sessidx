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

Each query first indexes new and changed logs within a two-second budget. Nothing runs in the background. After an upgrade changes how logs are parsed, queries reindex the older files within the same budget, and results stay incomplete until that is done. Run `sessidx index` to finish at once. When an upgrade changes the index's tables, its release notes say to run `sessidx index`, which takes as long as the first one. The [refresh contract](cli.md#refresh) defines coverage and recovery.

## Where it looks

Sessidx finds each supported agent's sessions in their [default directories](cli.md#sources-and-database), and the log of [commands you type](cli.md#typed-commands) if a shell hook writes one. If yours are elsewhere, pass `--root SOURCE=PATH` for each, because `--root` replaces every default.

## Keep history searchable

When an agent deletes an old session file, Sessidx drops its rows too, and the session is no longer searchable, unless [`sessidx archive pack`](cli.md#archive) copied it before. That command keeps compressed copies of logs idle for 90 days, which stay searchable and can be restored, but which the agent cannot continue. It covers Claude Code, Codex, and Pi. OpenCode keeps all its sessions in one database, so there is no file per session to archive, and archiving has not been tried on old sessions of Antigravity CLI or GitHub Copilot CLI.

Claude Code deletes transcripts older than [`cleanupPeriodDays`](https://code.claude.com/docs/en/claude-directory#cleaned-up-automatically), 30 days by default. Raise it to keep a longer searchable history. To archive those sessions, set it well above 90 and run `sessidx archive pack` regularly, because a session deleted before it has been idle for 90 days never reaches the archive. Transcripts of sessions you started in Claude Desktop or Cowork, or most recently continued there, are kept at any age by default.

## Build from source

You need Rust at or above the `rust-version` in [Cargo.toml](../Cargo.toml). Bundled SQLite needs a C compiler, provided by the Xcode Command Line Tools. The code uses Unix file APIs.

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
