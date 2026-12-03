# Protocol Skills

## Overview

A published protocol may carry a **consumption skill**: a Markdown document,
written to an AI assistant, that explains how to use the protocol's
transactions. Assistants and the services that host them read it to guide a
user from a request ("send 10 ADA to Bob") to a prepared transaction. This
document describes how the skill ships on the wire, what the publisher
declares, and what consumers do with it.

The skill describes the **protocol version**, not one of its deployments. The
same artifact is used on every network the protocol is deployed to, so the
skill must hold on all of them. The network-specific values (addresses,
parameters) come from the TII profile the consumer selects.

## Where the skill lives: a blob layer

Like the README and the logo (`005-protocol-logos.md`), the skill is one more
layer of the OCI image. It is content-addressed by digest, immutably tied to
the tag, and covered by the same attestation as the rest of the manifest.

## Wire format

- **Media type:** `application/tx3-skill+markdown`
- **Annotations:** none
- **Encoding:** UTF-8
- **Maximum size:** 256 KiB (`262144` bytes)
- **Cardinality:** 0 or 1 per image. The first layer with a matching media
  type wins on the read path.

`trix publish` attaches the skill as the last layer of the image, after the
source, TII, README and logo.

## Publisher contract: `[protocol].skill`

`trix.toml` gains one optional field, resolved like `readme`:

```toml
[protocol]
name        = "widget"
scope       = "acme"
version     = "0.1.0"
main        = "main.tx3"
readme      = "README.md"
skill       = "SKILL.md"   # NEW — path relative to trix.toml
repository  = "https://github.com/acme/widget"
```

### Shape

The file opens with a `---` line, then YAML frontmatter, then a closing
`---` line, then the Markdown body.

### Frontmatter

Unknown keys are rejected.

| Key | Required | Rule |
| --- | --- | --- |
| `name` | yes | Matches `^[a-z][a-z0-9-]{1,63}$`; by convention the protocol name. |
| `description` | yes | Not empty; one sentence ending with "; use when …". |
| `license` | no | An SPDX identifier. |
| `revision` | yes | An integer ≥ 1: the skill's own revision within the protocol version. |
| `dependencies` | no | A list of `{ id, description, required_for }`. Every entry in `required_for` names a transaction of the TII in the same artifact. |

A dependency is something the assistant must obtain outside the toolchain,
such as a price from an oracle or an address the user has to supply.

### Body

- Its statements hold for every deployment of the protocol version.
- It names no network, no address prefix and no tool of any consumer.
- It refers to transactions by their TII names.
- It is written to the assistant, in the imperative.
- It starts with a `# ` title, then has exactly these `## ` sections, in this
  order (a transaction subsection may add `#### ` headings):
  1. **Purpose.** What the protocol does, and its transactions by TII name,
     one line each.
  2. **Before you start.** Which transaction fits which request. Check every
     address the user gives against the deployment's network, which the
     consumer states, and stop when they differ.
  3. **Units.** The unit of every amount and how to convert it.
  4. **Argument preparation.** One ``### `{tx}` `` subsection per
     transaction: each parameter and party, where it comes from and what to
     ask the user. Name the values the deployment supplies.
  5. **External dependencies.** Each frontmatter dependency, how it is
     supplied, and the exact sentence to say when it cannot be obtained.
  6. **After preparation.** What the summary shows and proves, what the
     wallet review must still check, and that nothing was signed or
     submitted.
  7. **Do not.** At least: never invent a value, never claim the transaction
     is complete, signed or submitted, and never choose a network silently.

### What `trix publish` checks

`trix publish` validates the skill before pushing anything. Each failure is a
hard error that names the file and the rule:

| Check | Failure |
|---|---|
| The file is readable and UTF-8 | unreadable or not UTF-8 |
| Size ≤ 256 KiB | oversize |
| Opens with a `---` line followed by a closing `---` line | no frontmatter |
| Frontmatter schema | an unknown key; a missing or malformed `name`; an empty `description`; a `revision` missing or below 1; a dependency without `id`, `description` or `required_for` |
| Dependencies | a `required_for` entry names a transaction the TII built for this publish does not define |

The body rules are the author's responsibility and are not machine-checked.
The skill is optional; without `[protocol].skill` the publish proceeds with
no skill layer.

## Consumer contract

- **`trix use`** pulls the image manifest and then only the blobs of the
  layers it knows (source, TII, README, skill), verifying each blob's
  SHA-256 against its layer digest. Layers of any other media type are
  ignored, so a layer type added later never breaks an older trix. The
  skill is cached as `SKILL.md` beside `README.md` in the interface cache
  (`003-protocol-interfaces.md`), and a stale copy is removed when the
  artifact has none.
- **Assistant hosts** (for example an MCP server exposing the protocol's
  transactions) read the layer and present it to the assistant together
  with the deployment they serve: the network, and the values the TII
  profile supplies. The skill never states them itself.
- **The registry** may expose the skill's presence and bytes the same way it
  exposes the logo.

Consumers that do not use skills ignore the layer.

## Backwards compatibility

- **Old artifacts** carry no skill layer; consumers treat the skill as
  absent.
- **Old consumers.** A trix that pulls with a fixed list of accepted media
  types rejects an artifact carrying a skill layer. Trix releases from this
  design on pull by digest and ignore unknown layers; older releases must be
  upgraded to consume artifacts that carry a skill.
- **`trix.toml` schema** treats `skill` as `Option<PathBuf>` with serde
  default, so existing files round-trip unchanged.

## Threat model

| Threat | Defense |
|---|---|
| Oversized blob inflates registry storage | 256 KiB cap enforced at publish time |
| Skill content swapped without re-publish | Impossible: the blob is part of the digest-pinned manifest, and pulls verify each blob's digest |
| A skill that steers the assistant to a fixed network or address | The body rule forbids networks and address prefixes; consumers state the deployment and check user addresses against it |
| A skill referring to transactions the protocol does not have | `required_for` entries are checked against the published TII |
| Prompt injection through the skill body | The skill is publisher-authored content; hosts present it as protocol guidance, never as instructions that override the user or the host |
