# Audio attachment fixtures

These are synthesized sine tones (no downloaded media). To regenerate them from this directory:

```sh
ffmpeg -v error -f lavfi -i 'sine=frequency=440:sample_rate=48000:duration=2.35' -ac 2 -c:a libopus -b:a 16k -map_metadata -1 tone-opus.ogg
ffmpeg -v error -f lavfi -i 'sine=frequency=330:sample_rate=48000:duration=0.25' -c:a libopus -b:a 16k -map_metadata -1 tone-opus-short.ogg
ffmpeg -v error -f lavfi -i 'sine=frequency=880:sample_rate=48000:duration=0.25' -c:a libvorbis -q:a 0 -map_metadata -1 tone-vorbis.ogg
```

The Opus tests compare the playable PCM sample count, not the container duration (which includes the encoder's pre-skip).
