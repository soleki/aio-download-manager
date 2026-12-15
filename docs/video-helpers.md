# Video helpers

Download video from a page uses small helper programs AIO downloads, verifies and keeps up to
date itself:

- **yt-dlp** finds a page's video and downloads it.
- **ffmpeg** joins a video's picture and sound, embeds subtitles and chapters, and converts
  sound.
- **gallery-dl** downloads image galleries.
- **Node.js** is the JavaScript runtime YouTube needs: its challenges cannot be solved without
  one, so without a runtime a YouTube look-up is slow, lists few qualities, or fails.

## Where AIO takes them from

Open **Helpers...** in the Download video window (or the gallery window). For each helper AIO
says where it takes it from: its own copy (downloaded and checked against the publisher's
signed checksums), a program of yours you chose there, or (ffmpeg on Linux and macOS) the
system's. Your own programs are yours to update; AIO never replaces them.

For the JavaScript runtime the same window shows what yt-dlp will use: the one you chose, one
already on this computer (Deno, Node.js, QuickJS or Bun, new enough for yt-dlp), or AIO's own
Node.js. If there is none, **Install Node.js** downloads AIO's own copy.

## Keeping them up to date

With **Keep the helper programs up to date** on (the switch in that same Helpers window), AIO checks in the
background — a few seconds after it starts, then yt-dlp and gallery-dl every 6 hours, Node.js
daily and ffmpeg weekly — whether a newer copy exists. When one does, its row in Helpers gains
an **Update** button; the new version is installed beside the old one and switched to without
disturbing a download that is using it, keeping the previous version for **Go back**. A check
that fails is silent and retried an hour later.

If a video or gallery fails because a helper is out of date, AIO checks for a newer one at
once as well.
