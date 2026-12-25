# ReplayTrace

An instant-replay recorder for Linux games. It keeps the last minutes of a game in memory and
writes a clip when you press a key.

It is a companion to [FrameTrace](https://github.com/Pettersen3008/frametrace) and follows the
same rules: Rust, as few dependencies as possible, and nothing on a game's presentation path that
allocates, blocks or does I/O.

## Status

Two milestones are built: the encoder and the file writer, and a recorder that keeps the last
two minutes in memory and writes a clip of them when asked. Nothing records a game yet, so what
the recorder records is a test pattern. The work is planned as milestones in the
[issues](https://github.com/Pettersen3008/replaytrace/issues), and each one is verified on real
hardware before the next one starts.

## Recording and saving

```sh
replaytrace recorder --test-pattern &
replaytrace save
```

The recorder encodes 60 pictures a second on the GPU and keeps the newest two minutes in memory
that it reserves when it starts. Nothing touches the disk until a save. It runs until it is
killed, with Ctrl+C or `kill`; all it loses is the pictures in memory.

`replaytrace save` writes the last 30 seconds to
`~/Videos/ReplayTrace/Test pattern/<date> <time>.mp4`, named for the local time of the save, and
prints the file, its length and the number of pictures in it.

- A clip starts at a keyframe, and there is one a second, so it is up to a second longer than
  asked. It ends with the last picture that was complete when the save was asked for.
- Saving again within 4 seconds of the answer writes the same file again with the last minute,
  and a third time with the last two minutes. The clip still ends where the first save did.
- `replaytrace save 90` writes the last 90 seconds. A save with a length is never extended.
- If the recorder holds less than was asked for, the clip is all it holds, and the answer says so.
- The recording goes on while a clip is written. The clip is written under another name and
  takes its own once it is complete and on the disk, so a save that fails leaves no file and
  harms none that was there.
- `replaytrace status` prints how many pictures were encoded, how many were skipped or missed,
  the most a picture was late, and what the recorder holds.

`save` and `status` exit with a failure and one line that says why if no recorder runs or the
clip could not be written. They reach the recorder through a socket, `replaytrace.sock` in
`$XDG_RUNTIME_DIR`. What is said on it is described at the top of
[`control.rs`](src/bin/replaytrace/control.rs).

### Limits

- Only the test pattern can be recorded.
- The memory is 95 blocks of 8 MiB, 797 MB: 122 seconds at the highest bitrate, 45 Mbit/s, and
  12 seconds more for the recorder to go on in while a save reads the rest. All of it is in use
  from the start, whatever the bitrate of the pictures: measured for 15 minutes, the recorder
  took 833.6 MB in its first minute and 834.3 MB from the third on.
- A save that is still being written when the recorder has run out of blocks makes it skip
  pictures: it says so, counts them, and goes on with a keyframe when the save is done. The clip
  being written is unharmed, and later clips lack the pictures that were skipped. A full recorder
  at the highest bitrate has those 12 seconds. With the test pattern, which takes 33 Mbit/s, it
  took 69 seconds of a save that was held up on purpose. Writing a two-minute clip, 500 MB, took
  0.1 seconds on an NVMe disk.
- Each save closes the block that is being written, so up to 8 MiB stay empty until that block
  is reused. At the highest bitrate each save in two minutes shortens what the recorder holds by
  up to a second and a half.
- Two saves with a length in the same second get the same name, and the second replaces the
  first.
- The clips go to `~/Videos`, whatever the desktop names as the directory for videos.
- A recorder that is killed leaves its socket file behind. The next one replaces it.

## Checking that a machine can record

```sh
cargo run --release -- check-encode --seconds 10
```

This encodes ten seconds of a test pattern to H.264 on the GPU with Vulkan Video, as fast as
the GPU goes, and writes `replaytrace-check.mp4`: 2560 by 1440 at 60 frames a second, High
profile, 30 Mbit/s on average. It prints how long the GPU took for a frame and the bitrate it
reached. On a machine that cannot record, it says in one line what is missing.

Each picture of the pattern carries its number. A second program has `ffmpeg` decode a clip and
checks that every picture is there once and in order:

```sh
cargo run --release --example check_frames -- replaytrace-check.mp4 600
```

It checks a clip saved from the recorder as well, which starts with whatever number the recorder
had reached. The second argument, the number of pictures the clip should hold, can be left out.

On a Radeon RX 9070 XT with Mesa 26.3.3 a frame takes 2.5 ms to encode, at the median and at the
99th percentile.

The encoder takes its pictures as RGB and lets the GPU convert them, which needs the Vulkan
extension `VK_VALVE_video_encode_rgb_conversion`. Mesa's RADV has it for AMD GPUs.

### Limits

- `check-encode` takes at most ten minutes. The memory for the clip is set aside for the highest
  bitrate, 45 Mbit/s, which makes 3.4 GB of ten minutes, and the file writer stores sizes in 32
  bits, which ends just under 4 GiB.
- The Vulkan validation layer reports two errors while the encoder starts, and none while it
  encodes. Both come from the RGB extension being new, and neither is fixed by a change here:
  - `VUID-VkImageViewCreateInfo-image-08336`. RADV names BGRA as a format to encode from, but
    does not list encoding among the features of that format, which is where the layer looks.
  - `VUID-VkQueryPoolCreateInfo-pNext-pNext`. The query pool has to name the profile of the
    session, and the Vulkan registry does not yet allow the extension's part of a profile in a
    query pool. Leaving that part out makes the layer report a profile mismatch for every picture.
- It has run on one machine. Another driver, or the fallback to the second tuning mode, is untested.

## How it will work

- **A Vulkan layer in the game** copies a frame to a shared image up to 60 times a second, before
  any overlay is drawn on it. It also draws a small indicator and a card that confirms a save.
- **A recorder process** encodes those frames on the GPU with Vulkan Video and keeps the last two
  minutes in a fixed block of memory. Nothing touches the disk until a save.
- **`replaytrace save`** saves the last 30 seconds. You bind it to a key in your desktop, so
  nothing reads the keyboard inside the game.

The first target is one machine: a Radeon RX 9070 XT with Mesa RADV, on Arch Linux under Hyprland.

## License

[MIT](LICENSE).
