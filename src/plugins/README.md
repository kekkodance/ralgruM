# Built-in plugins

Plugins are Rust modules compiled into ralgruM, not separately installed code.
Each plugin lives in `src/plugins/<id>/`, where `<id>` is a unique lowercase
letter, digit, or hyphen name. Add its module and `PluginDefinition` to
`src/plugins/mod.rs`. The registry test checks IDs, required metadata, and
that every registered plugin has a matching folder.

The definition supplies the card's name, icon, and description,
plus an enable validation hook and enable and disable callbacks. Validation
runs on a background thread for user toggles; startup validation should be
quick. Callbacks run on the GPUI application thread and must not block it.
Provide `on_startup` when startup-only behavior needs to differ from a user
toggle; it replaces `on_enable` during app startup. Enabling a plugin should be
safe to call once on startup or after a user toggle, and disabling it should
undo its active subscriptions and other runtime effects. Only provide `open_ui`
when the integration exposes its own interface and `open_settings` when it has
settings. The plugin owns those windows, dialogs, and its settings storage; the
shared `plugin_settings.json` file only tracks enabled states.

Users receive plugin code and updates through normal ralgruM releases. PRs
adding plugins are reviewed as application code. There is no dynamic loader,
repository installer, or independent plugin update channel.
