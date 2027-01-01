---
'lg-luma': patch
---

Use less memory and CPU: after ten seconds in the background Luma frees its pictures and text, Home Assistant updates are grouped and redraw only when something on screen changed, HDMI inputs are checked less often, the video wallpaper wakes the processor once per frame, and Chinese and Korean fonts are read from storage as needed.
