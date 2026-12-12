Fixtures for the Gemini `generateContent` parser (ADR-471). No network.

`gemini_live_shape.json` wraps a real 1024x1024 JPEG returned by the 2026-10-13 live check
in the documented response shape, with a
`thoughtSignature` riding on the image part as seen live. The other files are hand-written
minimal shapes (a 1x1 PNG, a 1x1 JPEG header, error and safety bodies).
