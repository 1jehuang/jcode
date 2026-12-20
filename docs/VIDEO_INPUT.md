# Video attachments

In the terminal, drop a local video into the prompt or paste its file path.
Look for `[video 1]`, type a question, then send. Images and videos share the
same numbering. Delete a marker to detach that file. Typing the marker by hand
does not attach a video. Automatic path attachment is disabled over SSH. Use
`jcode run --video` with a file on the machine running that command instead.

For a one-shot request, use `--video` once per file:

```sh
jcode run --model gpt-6.3-astra --video 'screen recording.mp4' 'When does the dialog disappear?'
jcode run --serverless --video before.mp4 --video after.mp4 'Compare the two transitions.'
```

Desktop accepts drops and has an attachment picker next to the microphone.
In mobile builds with video support, use **+** and select a video. The
computer running the session must also support video attachments.

## What the model receives

| Selected route | Input |
| --- | --- |
| GPT-6.3 Astra with an OpenAI API key (`openai-api`) | Native Responses video reference. Jcode answers the model's metadata and `video_read` requests with selected frames and audio from the original file. |
| GPT-6.3 Astra with a ChatGPT/Codex sign-in | **Silent preview:** up to 12 timestamped still frames per clip. This endpoint does not accept `video_read`. It cannot hear speech or sounds, and may miss brief changes between frames. |
| Video-capable Gemini chat models | Original video bytes as inline media. |
| Video-capable OpenRouter chat models | Original video bytes in a `video_url` data URL. Arbitrary OpenAI-compatible endpoints do not automatically support this format. |

If the selected route cannot accept a new video, switch models or remove it.
When you switch to an incompatible model, Jcode omits older clips from that
model's requests without deleting the originals from the session.

## If an older server treated a video as an image

If a video caused an `image_url` error, update Jcode and resume the same
session. Ask about the clip already in the conversation. Jcode recognizes
the saved video by its MIME type, so you don't need to attach it again.

If the terminal says the server cannot receive video, the draft has not
been sent. Stash it with Ctrl+S, run `/server-reload` after updating the
server, then press Ctrl+S again to restore the draft and send it.

## Setup and limits

- For either Astra route, install **FFmpeg 6 or later** with `ffmpeg` and
  `ffprobe` on the submitting client's `PATH`. Both must list `fd` under
  input protocols when run with `-hide_banner -protocols`. Restart the client
  or daemon if it was started before you changed `PATH`.
- For serverless turns, update the client and gateway and keep the submitting
  client connected. The gateway can receive and store the video as part of
  the conversation, but sends decoding requests back to that client. It does
  not run FFmpeg on the shared host. Only attach clips you intend to share.
- Each clip can be up to **16 MiB** before base64 encoding. Try MP4 with H.264
  video first. MOV and WebM are also accepted, subject to the provider's
  codec and size limits. Serverless requests have a **32 MiB** limit including
  encoded files, history and other request data. Trim clips or start a fresh
  conversation if a combined request is too large.
- Synced mobile commands have a smaller budget: **four attachments and 1 MiB
  total** before encoding, including images. Use MP4, MOV or WebM.
- Native Astra requests have a budget of 24 media calls and 40 MiB of replayed
  media per completion. If you reach it, ask about a shorter interval.
