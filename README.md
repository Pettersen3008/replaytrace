# ReplayTrace

An instant-replay recorder for Linux games. It keeps the last minutes of a game in memory and
writes a clip when you press a key.

It is a companion to [FrameTrace](https://github.com/Pettersen3008/frametrace) and follows the
same rules: Rust, as few dependencies as possible, and nothing on a game's presentation path that
allocates, blocks or does I/O.

## Status

Nothing is built yet. The design is done, and the work is planned as milestones in the
[issues](https://github.com/Pettersen3008/replaytrace/issues). Each milestone is verified on real
hardware before the next one starts.

## How it will work

- **A Vulkan layer in the game** copies a frame to a shared image up to 60 times a second, before
  any overlay is drawn on it. It also draws a small indicator and a card that confirms a save.
- **A recorder process** encodes those frames on the GPU with Vulkan Video and keeps the last two
  minutes in a fixed block of memory. Nothing touches the disk until a save.
- **The `replaytrace` command** saves the last 30 seconds. You bind it to a key in your desktop, so
  nothing reads the keyboard inside the game.

The first target is one machine: a Radeon RX 9070 XT with Mesa RADV, on Arch Linux under Hyprland.

## License

[MIT](LICENSE).
