# Monot for OpenCode

Monot tells your next OpenCode session about the branch, the repo and you. This folder holds the plugin that connects OpenCode to the `monot` program, so install that program first. The plugin holds no logic: each hook runs `monot <hook> --opencode`, and the model calls that `monot` asks for go through your own OpenCode login. `tui.jsx` shows the status line of `monot` in the terminal app. The `package.json` in the root of the repo makes this folder installable.

It needs OpenCode 2.7.0 or later. Install steps: https://monot.dev/docs/install.html

OpenCode installs this folder from the `main` branch, not from a release. So a newer binary that the plugin needs must be released first.
