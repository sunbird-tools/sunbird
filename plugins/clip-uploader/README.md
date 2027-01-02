# ClipUploader

Choose a local file from the video button in the message bar on Windows x64.
Review the filename and destination, then press the send icon within 60 seconds.
The second press includes the text currently in that channel's message box.
Use the cross to cancel. Selecting another channel or account for confirmation
cancels the clip. The plugin leaves the draft in place even after success, so
check it before pressing Enter or sending another clip.

The separate `/clip` command and Discord's attachment button are unchanged.
ClipUploader requires a desktop build with the new `pick-clip` host function.

## Local preparation

Install FFmpeg and FFprobe with seekable `fd:` input support. The Windows
host looks for the Gyan FFmpeg full build in the per-user WinGet installation
or uses the absolute directory specified by `SUNBIRD_FFMPEG_DIR`. Both
executables must be in the same directory. Restart Phoenix after changing it.
ClipUploader does not download tools.

- Video up to 300 MiB. Compatible tracks can be remuxed. Larger inputs need
  compression enabled and target 95 MiB. Compression can reduce quality.
- Audio up to 100 MiB becomes a video with a black background.
- With ZIP enabled, other files of 20 to 100 MiB are stored **in full** in a
  ZIP with an MP4 preview. The recipient removes the last `.mp4` from
  `.zip.mp4` to open the archive. Only open archives from people you trust.

Final clips, including their marker, must fit in 100 MiB. Discord can still
reject a clip. The progress panel measures bytes written locally, not delivery.
Wait for the success notice. If Discord does not answer the final request,
check the channel before trying again. The plugin keeps the upload in that
case because the message may already have been accepted.

## Permissions and language

The file picker returns the prepared bytes and filename, not a local path.
The plugin uses gateway settings to follow Discord's language (Turkish or
English fallback), messages to read the current draft on confirmation,
Discord write access to reserve the upload and post the clip, and HTTP to
upload to the HTTPS address Discord returns. No draft is read on file selection.
