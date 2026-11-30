# TUI Skills

[Read the illustrated field guide](index.html) or open the portable [agent-terminal-design skill](agent-terminal-design/SKILL.md).

Use this skill when designing, implementing, or reviewing a terminal where a person supervises several coding agents. It applies to read-only monitors as well as consoles that can act on a verified request. It does not require a particular UI toolkit, provider, or network connection.

**Try it in Pi** from the repository root:

```sh
pi --skill ./TUI-Skills/agent-terminal-design
```

Then enter:

```text
/skill:agent-terminal-design Review our session picker. While I type in A,
B requests approval and C streams logs. At 80×24, which session receives
my draft? Show the evidence, or tell me what would verify it.
```

For another Agent Skills-compatible tool, load or copy the entire `agent-terminal-design/` directory into its configured skills location; keep `references/` beside `SKILL.md`. No global installation is performed by this collection.

**Contents:** the skill gives the workflow; the [worked design](agent-terminal-design/references/worked-design.md) shows screens and key routing; the [field tests](agent-terminal-design/references/field-tests.md) exercise behavior; the [project notes](agent-terminal-design/references/project-notes.md) link design choices to ten upstream projects.
