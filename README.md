# ReplayTrace

An instant-replay recorder for Linux games. It keeps the last minutes of a game in memory and
writes a clip when you press a key.

It is a companion to [FrameTrace](https://github.com/Pettersen3008/frametrace) and follows the
same rules: Rust, as few dependencies as possible, and nothing on a game's presentation path that
allocates, blocks or does I/O.

## Status

The first milestone is built: the encoder and the file writer the recorder will use, behind a
command that tries them out. Nothing records a game yet. The work is planned as milestones in the
[issues](https://github.com/Pettersen3008/replaytrace/issues), and each one is verified on real
hardware before the next one starts.

## Checking that a machine can record

```sh
cargo run --release -- check-encode --seconds 10
```

This encodes ten seconds of a test pattern to H.264 on the GPU with Vulkan Video and writes
`replaytrace-check.mp4`: 2560 by 1440 at 60 frames a second, High profile, 30 Mbit/s on average.
It prints how long the GPU took for a frame and the bitrate it reached. On a machine that cannot
record, it says in one line what is missing.

Each picture of the pattern carries its number. A second program has `ffmpeg` decode the clip and
checks that every picture is there once and in order:

```sh
cargo run --release --example check_frames -- replaytrace-check.mp4 600
```

On a Radeon RX 9070 XT with Mesa 26.3.3 a frame takes 2.5 ms to encode, at the median and at the
99th percentile.

The encoder takes its pictures as RGB and lets the GPU convert them, which needs the Vulkan
extension `VK_VALVE_video_encode_rgb_conversion`. Mesa's RADV has it for AMD GPUs.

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
