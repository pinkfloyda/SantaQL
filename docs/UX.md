# SantaQL TUI and website UX

This is the agreed behavior for the terminal workspace, the GitHub Pages homepage, and the browser reference. Read it before changing the layout, shortcuts, branding, or install guidance. Update it when an intentional UX change is agreed. The [language reference](reference.html) governs SantaQL syntax and semantics.

## Terminal workspace

- Keep interactive and batch presentation under [`src/ui/`](../src/ui/), with TUI implementation under [`src/ui/tui/`](../src/ui/tui/). The UI uses the existing compiler, plans, and DuckDB adapter.
- In a terminal, `santaql` opens the workspace. A single supported data file or directory opens it and loads the source. A query file, query flags, and redirected invocations follow the batch CLI.
- The welcome screen shows the three-line Santa hat above `{SantaQL}` and the installed version. Use green branding with a standard terminal color fallback. Honor `NO_COLOR`.
- Keep `load`, `catalog`, and `schema` at the command prompt. Repeated loads share one catalog across tabs. Reusing a canonical path keeps its assigned name. A different file with the same stem gets a numeric suffix.
- Keep file and directory completion after `load` and relation completion after `schema`. Tab completes or cycles matches, arrows navigate the suggestions, and Enter accepts. Up and Down browse command history when the completion menu is closed.
- Esc clears the command prompt and closes its suggestions or history picker.
- Infer interactive CSV and JSON schemas from a sample of up to 2,048 rows. Use Parquet metadata and honor JSON schema sidecars. Queries still read the complete source. Fields and types outside the sample may require a JSON schema sidecar or full batch inference.

### Drafts, tabs, and shortcuts

Each tab owns its draft and last successful result. Switch tabs without losing either. Show the draft on the left and JSON results on the right when both fit. Stack them in narrower terminals and use one focused pane in short terminals. A failed query keeps the draft and the last successful results available.

Wrap output to the pane width. Drag to select text, or click once and Shift-click to extend the selection from that point. Use Ctrl+A to select the whole focused draft or output and Ctrl+C or right-click to copy the selection. Ctrl+V pastes into drafts and the command prompt. Accept the equivalent Command shortcuts when forwarded by the terminal. Copy preserves original line breaks. Over SSH, use the terminal's Paste command and enable OSC 52 for clipboard writes.

Click **Query** on the welcome screen to open the editor. In a draft, put **Query** at the top-right of that pane. Click it or use Ctrl+R to run the draft. Keep **[+]** and the tab’s **[x]** as mouse controls.

| Shortcut | Action |
| --- | --- |
| Ctrl+T | Open a new query tab |
| Ctrl+R | Run the current draft |
| Shift+Tab | Cycle focus between the draft, output, and prompt |
| Ctrl+D | Close the current tab and return to the welcome screen after the last tab closes |
| Ctrl+P | Switch to the previous tab |
| Ctrl+N or Ctrl+] | Switch to the next tab |

The footer shows Shift+Tab for focus, Ctrl+A for pane selection, Ctrl+T for a new tab, and `quit` to exit. Show Ctrl+D while a tab is open and Ctrl+N/P when there are multiple tabs. Preserve Esc as the editor mode and suggestion dismissal key. Plain angle brackets, square brackets, and plus signs belong to the query while editing.

For terminal input checks, Ctrl+P and Ctrl+N usually arrive as `0x10` and `0x0e`. Legacy Ctrl+] arrives as `0x1d`. Preserve literal angle brackets when typing comparisons in the draft. [Terminal keyboard protocol](https://sw.kovidgoyal.net/kitty/keyboard-protocol/#legacy-ctrl-mapping-of-ascii-keys)

### Vim Hotkeys panel

- Open a fresh **Hotkeys (Vim-like)** guide for each new draft in the draft pane’s lower-right corner. Share the bottom and right border with the draft. Use regular-weight white text on a darker shade of the focus color, with a terminal palette fallback.
- Put `i` and Esc first, followed by `v` and `V` for character and line selection. Distinguish **VISUAL** from **VISUAL LINE** in the draft title.
- Keep the guide about Vim movement and editing. Include `h j k l`, `w b e`, `0` and `$`, `gg` and `G`, `O` and `o` for lines before and after the current line, and `A` for appending at line end. Show `dw` for cutting through intervening spaces before the next word, `d$` for cutting to line end, and `dd` for cutting the current line. Include yank, `p` and `P` for pasting after and before the cursor, and undo.
- Keep the draft usable with the guide open. In shorter panes, scroll within the guide to see more. The guide’s **[x]** dismisses it for the current tab. **[ Hotkeys ]** reopens it.

## Browser experience

- The [homepage](index.html) uses the green Santa hat above `{SantaQL}` in the header, with plain **SantaQL** as the browser tab title. Use the existing green palette in light and dark modes.
- Show each hotel comparison with SantaQL on the left and AsterixDB SQL++ on the right. Stack each pair on narrow screens.
- Arrange the case studies two per row on desktop and stack them on narrow screens. Keep the runnable query in each card expandable.
- The workspace preview shows the sample query and its JSON result side by side, with a short explanation of the Vim-like editor. Keep the preview based on a real SantaQL session and link to the full-size image. The [browser reference](reference.html#cli) carries the detailed CLI and TUI instructions.
- Put Homebrew first for Apple Silicon macOS. Include the macOS archive and curl instructions, Linux x86-64 and ARM64 executables with checksums and wget instructions, and Cargo source installation. Check versioned links against the actual published release when updating installation copy. Mark checkout-only behavior as such.
- Keep the homepage and reference usable on narrow screens. Let installation commands wrap visibly while keeping the original text copyable.

## Releases

Publish one version across crates.io, Homebrew, Apple Silicon macOS, and Linux x86-64 and ARM64. Match `Cargo.toml`, `Cargo.lock`, the Homebrew formula, and the versioned README and Pages links to the release tag.

Run release tests on the development Mac. Run `cargo test --locked --all-features`, then run `bash scripts/package-macos.sh VERSION` to build the Apple Silicon archive, verify its checksum, and query samples from the extracted package. The loopback SSH test checks batch JSON, bracketed paste, Vim modes and editing, pane focus, tab shortcuts, OSC 52 clipboard contents, prompt and output clearing, and terminal restoration on exit. The script writes the archive and `SHA256SUMS` to `__release/vVERSION` after the checks pass. Put the archive checksum in the formula before tagging.

Push the tag and create a draft GitHub release for it with the macOS archive and `SHA256SUMS` attached. Dispatch **SantaQL release** from the default branch. Leave **publish** off to build the two Linux artifacts. Enable **publish** to verify the staged macOS files against the tagged formula, attach the Linux files, publish the locked Cargo package, and update the Homebrew formula on the default branch. Set the `CARGO_REGISTRY_TOKEN` Actions secret for crates.io publication. An existing crate is accepted if its packaged commit matches the tag.

Once the downloads resolve, publish the install documentation on `main`. After Pages deploys, verify the live links and check that Homebrew installs the same version on the development Mac.

**Rust CI** runs on pushes to `main` and pull requests. It checks formatting, runs Rust unit and integration tests with all features, and runs the compiler tests without DuckDB or the terminal UI. It checks the OpenAlex and earthquake examples against the built CLI.

## Check a UX change

Run the relevant tests and exercise the changed behavior in a terminal. Check both side-by-side and stacked layouts for panel changes. For keyboard changes, check Insert mode, Normal mode, and any terminal encoding the shortcut depends on. For browser changes, check desktop and mobile widths, local anchors, and any changed download links.
