# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [Unreleased]
# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).

## [0.3.1](https://github.com/JorDunn/ratatoskr/compare/v0.3.0...v0.3.1) - 2026-12-25

### Fixed

- print the version for --version instead of starting the daemon
- *(systemd)* keep retrying when the daemon fails to start

## [0.3.0](https://github.com/JorDunn/ratatoskr/compare/v0.2.0...v0.3.0) - 2026-12-25

### Changed

- [**breaking**] rename the app to ratatoskr, with midgard-notifications as an alias

  the saola-notifications program, package and systemd
  unit are gone. The program is now `ratatoskr`, with
  `midgard-notifications` as an alias, and the unit is
  `midgard-notifications.service`. Before you install, run
  `systemctl --user disable --now saola-notifications.service`. When
  `makepkg -si` asks to remove `saola-notifications`, answer yes; after a
  cargo install, run `cargo uninstall saola-notifications` and delete the
  unit file you copied. Then run `systemctl --user daemon-reload` and
  `systemctl --user enable --now midgard-notifications.service`. Change the
  old name in your niri config, in a `saola-notifications.service.d` folder
  and in `RUST_LOG` filters (`ratatoskr=debug`). `GetServerInformation` now
  answers `Midgard Notifications`, with the vendor `Midgard`. Release tags
  are now `v<version>`.
- *(dbus)* [**breaking**] use the Midgard names on D-Bus

  io.saola.Notifications1 is now
  io.nodetwo.Midgard.Notifications1, at /io/nodetwo/Midgard/Notifications1,
  and captures are read from io.nodetwo.Midgard.Capture1. The old names do
  not work. Install this version together with the saola-panel and
  saola-capture versions that use the new names, and update any script or
  key binding that calls the old name.

## [0.2.0](https://github.com/JorDunn/saola-notifications/compare/saola-notifications-v0.1.1...saola-notifications-v0.2.0) - 2026-09-07

### Added

- move the saola-theme pin to v0.15.0 and close the two follow-up gaps
- move the saola-theme pin to v0.14.0 and remove the nine theme workarounds
- serve live control properties with PropertiesChanged (stage 9)
- bridge saola-capture signals and add auto-DND (stage 8)
- add the notification centre surface (stage 7)
- show action pills and emit ActionInvoked (stage 6)
- boot the layershell daemon and show toast cards (stage 5)
- add the pure notification store and hint parser (stage 4)
- serve the notification and control D-Bus interfaces (stage 3)
- load notifications.toml and reload it on change (stage 2)

### Fixed

- use as_chunks so clippy 1.98 passes in CI
- enable the wgpu and tiny-skia renderers (stage 10)
# Changelog

All notable changes to this project will be documented in this file.

The format is based on [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and this project adheres to [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
