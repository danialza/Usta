<div align="center">

<img src="brand/png/logo-lockup-720.png" alt="Usta" width="360" />

# Usta

### Your AI engineering team. Not an assistant.

*Most AI dev tools give you one helper.*<br/>
***Usta gives you a team — that talks to itself.***

<p>
  <a href="https://github.com/danialza/Usta/actions/workflows/ci.yml"><img alt="CI" src="https://img.shields.io/github/actions/workflow/status/danialza/Usta/ci.yml?branch=main&style=for-the-badge&label=CI&labelColor=111110"></a>
  <a href="https://github.com/danialza/Usta/releases/latest"><img alt="Release" src="https://img.shields.io/github/v/release/danialza/Usta?style=for-the-badge&color=FFC400&labelColor=111110"></a>
  <a href="LICENSE"><img alt="License" src="https://img.shields.io/badge/license-MIT-EDEBE4?style=for-the-badge&labelColor=111110"></a>
  <img alt="macOS 15+" src="https://img.shields.io/badge/macOS-15+-EDEBE4?style=for-the-badge&logo=apple&logoColor=white&labelColor=111110">
  <img alt="Swift 6" src="https://img.shields.io/badge/Swift-6-EDEBE4?style=for-the-badge&logo=swift&logoColor=white&labelColor=111110">
  <img alt="Rust" src="https://img.shields.io/badge/Rust-stable-EDEBE4?style=for-the-badge&logo=rust&logoColor=white&labelColor=111110">
</p>

<p>
  <strong>Dynamic specialist team</strong> ·
  <strong>Shared event bus</strong> ·
  <strong>PM auto-orchestration</strong> ·
  <strong>Native macOS</strong>
</p>

<br/>

<img src="brand/screenshots/guide/08-workspace-hero.png" alt="Usta workspace — a full team of specialist agents working in parallel on one project, coordinating through a shared event bus" width="100%" />

<sub><strong>One workspace. A full team of specialists. One shared event bus.</strong></sub>

<br/><br/>

<p>
  <a href="https://github.com/danialza/Usta/releases"><strong>↓ Download for macOS</strong></a> ·
  <a href="https://usta-ai.vercel.app"><strong>🌐 Website</strong></a> ·
  <a href="https://usta-ai.vercel.app/guide.html"><strong>📖 Visual Guide</strong></a>
</p>

</div>

---

## What is Usta?

**Usta** ("master craftsman" in Turkish & Azerbaijani) is a native macOS IDE that runs a **panel of AI specialists in parallel** — each with its own role, system prompt, toolbelt, and live CLI session. They don't take turns. They work together.

You describe a project once. A **PM agent** reads it, decides which specialists are needed (frontend, backend, DBA, QA, security, designer, animator, devops, docs — whatever the project actually calls for), writes each role's brief on the fly, and launches them as separate terminals. They coordinate through a **shared event bus**: frontend ships a component → QA wakes up and writes tests → tests pass → done. If tests fail, the right role gets reopened automatically.

You stop being the project manager. You ship the feature. The team ships the diff.

> 📖 **[See the full visual guide → usta-ai.vercel.app/guide.html](https://usta-ai.vercel.app/guide.html)**
> Ten illustrated steps showing exactly how to go from idea to a working team. Real screenshots.

---

## Why this exists

I spent months pair-programming with Claude on real projects. Every time it felt like I was talking to a brilliant assistant — never a *team*. Real projects aren't built by one person. Someone writes the spec. Someone codes the API. Someone tests. Someone deploys. The handoffs are the work.

I wanted AI tooling that worked the same way. So I built it.

---

## Highlights

- 🧠 **PM auto-orchestration** — the team is shaped to fit your project, not picked from a fixed menu.
- 🎟 **Your Claude plan is enough** — with Claude Code installed and signed in, Usta plans the team and runs it on your plan. API keys are optional.
- 📦 **Ready-made teams** — a web app team and an API service team come with the app.
- 🔀 **Shared event bus** — SQLite-backed pub/sub, fuzzy topic match, auto inter-agent reactions.
- ⚡ **Real PTYs per role** — SwiftTerm, with scrollback that survives daemon restarts.
- 👁 **Idle watcher** — daemon detects when a role finishes and publishes its announcements.
- 🚧 **Bottleneck detector** — global "Next Action" bar always tells you which role to unblock next.
- 🔌 **Pluggable LLMs** — Anthropic, Gemini, local Ollama. Per-role. Local-first is real.
- 🛠 **MCP server included** — drive Usta's bus from any MCP-compatible client.
- 🔐 **Keychain-backed** — API keys are kept in the macOS Keychain, never in a file.
- 🎯 **Skills system** — `caveman`, `memory`, `grill`, `tdd`, `diagnose` — pre-loaded, one-click invoke.
- 📐 **Grill flow** — PM asks sharp clarifying questions *before* scaffolding so the team has real context.

---

## Install

**Homebrew (recommended)**

```sh
brew install --cask danialza/usta/usta
```

Then open **Usta** from Applications — done.

**Manual**

1. Grab the latest `Usta-macOS.dmg` from [Releases](https://github.com/danialza/Usta/releases) and drag **Usta.app** into **Applications**.
2. v0.2.0 and older are not notarised by Apple, so run this once in Terminal (later versions open normally):
   ```
   xattr -dr com.apple.quarantine /Applications/Usta.app
   ```
3. Open **Usta**. The daemon spawns automatically.

**What you need:** at least one coding CLI. [Claude Code](https://claude.com/claude-code) with a Claude plan covers everything; Codex, Gemini CLI and Aider (with Ollama) work too. Settings → **On this Mac** shows what Usta found and how to install the rest.

> This is how `main` works. **v0.2.0 and older** need an API key to plan a team.

> 🕹 Just looking? Hit **“Watch the demo”** on the welcome screen — it replays a team run so you can see the orchestration before setting anything up.

> 📖 First time? Walk through the full 10-step guide: **[usta-ai.vercel.app/guide.html](https://usta-ai.vercel.app/guide.html)**

---

## What agents may do on your Mac

Usta runs real coding CLIs in real terminals, with your user's rights. These are the limits:

- **A project's own commands need your OK.** A repo or a shared team file can carry roles with their own command, or roles allowed to change files and run commands unasked. Usta shows you the exact text before any of it runs, and asks again when it changes.
- **Codex runs in its sandbox** (`-a on-request -s workspace-write`). By default it can change files in the project only and has no network; for anything more it asks in its terminal.
- **Claude Code and Gemini CLI run with their own permission settings** and ask in their terminal. Usta doesn't put them in a sandbox.
- **Aider** (local Ollama models) runs with `--yes-always`: it edits project files without asking.
- **Only Usta's own MCP server is approved in advance.** Any other server in a project's `.mcp.json` is for you to accept in Claude Code.
- **Quitting stops the agents.** Closing a terminal ends the agent in it and what it started. When you quit, Usta stops the rest, unless you choose to keep them running.
- **API keys** are in one Keychain item. The daemon gets them as environment variables, and so do the terminals it opens: an agent can read them.

> This describes the code on `main`. **v0.2.0 and older** don't have these limits: they start Codex without its sandbox, approve every MCP server of a project and keep API keys in a plain file (`~/Library/Application Support/usta/secrets.json`). The next version moves that file into the Keychain and deletes it.

---

## Tech stack

SwiftUI (macOS 15+) · Swift 6 concurrency · Rust + tokio daemon · tonic gRPC over Unix Domain Socket · SwiftTerm (real PTYs) · SQLite (events, scrollback, role state) · Anthropic / Gemini / Ollama (pluggable per role) · MCP stdio server.

---

## Roadmap

- [ ] Linux + Windows
- [ ] Fully local-only mode (Ollama-backbone, no cloud)
- [ ] Community role marketplace (share custom YAMLs)
- [ ] Cloud sync for the event log
- [ ] VS Code extension as alternative shell

---

## Contributing

PRs welcome. For non-trivial changes, open an issue first. See **[CONTRIBUTING.md](CONTRIBUTING.md)**.

---

## License & trademark

Code: **[MIT](LICENSE)**.
The **Usta** name and visual identity: **[TRADEMARK.md](TRADEMARK.md)**.

---

## Credits

Built by **[@danialza](https://github.com/danialza)** · [LinkedIn](https://www.linkedin.com/in/danialza/)

Standing on the shoulders of [SwiftTerm](https://github.com/migueldeicaza/SwiftTerm), [tonic](https://github.com/hyperium/tonic), Anthropic Claude Code, Google Gemini, and the Ollama community.

---

<div align="center">

### If Usta saves you time, **give it a ⭐**
*That's the fuel.*

<br/>

[**↓ Download for macOS**](https://github.com/danialza/Usta/releases) · [**🌐 Website**](https://usta-ai.vercel.app) · [**📖 Guide**](https://usta-ai.vercel.app/guide.html)

</div>
