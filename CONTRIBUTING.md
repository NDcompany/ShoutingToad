# Contributing to ShoutingToad

Thanks for looking. You can help without writing Rust: write a rule for a platform you know, test the app on your system, fix a sentence in the guide, report a check that got it wrong.

## Find something to do

- [Good first issues](https://github.com/NDcompany/ShoutingToad/issues?q=is%3Aissue+is%3Aopen+label%3A%22good+first+issue%22): small, with the files to start in and how to test them.
- [Help wanted](https://github.com/NDcompany/ShoutingToad/issues?q=is%3Aissue+is%3Aopen+label%3A%22help+wanted%22): bigger, or needs hardware we don't have.
- Found a bug or have an idea? [Open an issue](https://github.com/NDcompany/ShoutingToad/issues/new/choose) before you write a lot of code, so nobody builds something that can't be merged.

To take an issue, write "I'll take this" in it. It is yours for 14 days. After that somebody else may ask for it. If you get stuck, say so in the issue. That is fine, and it helps the next person.

## Set up

You need stable [Rust](https://rustup.rs), 1.87 or newer. On Linux, install the windowing libraries first: `sudo apt install libxcb-render0-dev libxcb-shape0-dev libxcb-xfixes0-dev libxkbcommon-dev libgl1-mesa-dev`. The rendering tests use Chrome, Chromium or Edge, and skip themselves if you have none. You don't need a website or an account: the tests start their own small sites.

```bash
git clone https://github.com/<you>/ShoutingToad
cd ShoutingToad
cargo run
```

| You are changing | Folder | Run before you open a pull request |
| --- | --- | --- |
| Rule pack (no Rust) | `rules` | `cargo run -- rules validate rules/<file>.toml`, then `cargo test --test rules` |
| Technology fingerprints (no Rust) | `rules/fingerprints.toml` | `cargo test --lib fingerprints` |
| A check | `src/checks.rs`, `src/checks`, `src/audit.rs` | `cargo test` |
| Desktop app | `src/app.rs`, `src/app` | `cargo run` to see it, then `cargo test` |
| Crawler and network | `src/crawler.rs`, `src/net.rs`, `src/backend.rs` | `cargo test` |
| Pages loaded in a browser | `src/render.rs` | `cargo test --test render`, with Chrome or Edge installed |
| Command line and reports | `src/cli.rs`, `src/report.rs` | `cargo test` |
| Installers | `installer` | install and uninstall once on that system |
| Guide | the [wiki](https://github.com/NDcompany/ShoutingToad/wiki) | send the new text in an issue; the wiki takes no pull requests |

For any Rust change, also run `cargo fmt --all -- --check` and `cargo clippy --all-targets -- -D warnings`. The automatic checks run the same commands, and the tests on Linux, Windows and macOS.

The rule format is in [`docs/rule-packs.md`](docs/rule-packs.md). The other file formats are in [`docs`](docs).

## Open a pull request

1. Fork the repository and make a branch in your fork.
2. Change one thing per pull request. Small ones get reviewed first.
3. Add or change a test when you change behaviour.
4. For anything visible, add a screenshot from before and after. Crawl a site you own or `example.com`: never show a client's site, a password or an API key.
5. Fill in the short form that opens with the pull request.

A few rules keep the tool safe:

- ShoutingToad stays polite: it obeys robots.txt by default, keeps to its speed limits, and never tries to get past a bot check or a login.
- It runs on the user's computer. Nothing may send crawl data anywhere the user didn't choose.
- A page we crawl can be hostile. Text from it is escaped in every report, and it never decides a file path or a command.
- A new check needs a test with a page that fails it and a page that passes it. A false alarm is worse than a missed problem.
- A new crate needs a reason in the pull request. Don't copy code, texts or lists from other SEO tools.
- A large or risky feature goes in switched off, behind a setting, until people have tried it.
- AI tools are fine. Say that you used one, read every line yourself and test it. We close pull requests that nobody has run.

## What happens next

1. The first time you contribute, a maintainer starts the automatic checks by hand.
2. We read the change and try it. For app and crawler changes we build it and run it on a real site.
3. We answer within 7 days, with a yes, with questions, or with a no and the reason.
4. Every merged pull request becomes one commit on `main`, so a change that causes trouble can be taken out again without touching the others.
5. Your change ships in the next release, and the release notes name you.

## Credit

There is no money in this today. What you get is credit, for code and also for testing, design, translation and documentation: in the release notes, in the contributors list in the [README](README.md#contributors), and on the [ScriptXeno](https://scriptxeno.github.io) blog.

We only list people who say yes. Choose the name and link in the pull request form, and ask us at any time to change or remove them.

## Licence

ShoutingToad is free under the [AGPL-3.0](LICENSE), or any later version. By contributing you agree that your work is published under the same licence. You keep the copyright, and there is no agreement to sign.

## Security problems

Please don't open a public issue. Follow [SECURITY.md](SECURITY.md).

## Behaviour

The [code of conduct](CODE_OF_CONDUCT.md) applies everywhere in this project.
