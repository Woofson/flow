# Remote Flow

Low-latency remote streaming for games and CAD, with its own protocol. Host
agents and native clients run on Linux and Windows, next to a lighter web
client. A USB gateway makes a SpaceMouse on the client work on the host.

Remote Flow extends Remote and also runs standalone.

**Status:** early development. On Hyprland with an NVIDIA card, `flow-host` can
record a virtual display to an HEVC file, with the times of every frame next to
it. There is no streaming yet. Milestone 1, capture to file on Linux, is done.

```sh
flow-host capture --test-picture --seconds 30 --output test.h265
```

- [Spec](docs/SPEC.md): scope, protocol, targets and milestones
- [Decisions](docs/adr/): one file per technical decision
- `scripts/review.sh`: reviews a branch with local Ollama models

## Local review

Needs `git`, `curl`, `jq` and Ollama on the same machine.

```sh
scripts/review.sh
```

It compares the current branch with `main` and saves one report per model under
`reviews/`. The default tags are `qwen3.8:27b` and `gemma4:31b`. If yours differ:

```sh
env FLOW_REVIEW_MODELS="first-tag second-tag" scripts/review.sh
```

## Safety

Use it on a LAN or an overlay network such as NetBird. Do not expose a host
directly to the internet.

## Licence

Copyright (C) 2026 Bolt J Woofson. Licensed under the GNU Affero General Public
License, version 3 only: see [LICENSE](LICENSE). You may use, change and share it,
but if you pass it on, or let others use a changed version over a network, you must
share the source code under the same licence. There is no warranty.

`crates/flow-encode/src/nvidia/ffi.rs` is generated from NVIDIA and Khronos
headers and keeps their notices.
