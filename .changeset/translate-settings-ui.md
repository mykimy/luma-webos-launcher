---
'lg-luma': minor
---

Translate the settings, Smart Home and camera screens

Large parts of the UI were hard-coded English and stayed English in every
locale: the whole settings tree (General, Weather, Inputs, System, Widgets,
Stacks, Moonlight, Jellyfin, Plex, Wallpaper), the Smart Home dashboard,
detail sheets and camera screens, the Home Assistant pairing flow, and the
on-screen keyboard's field titles. They now read from the message catalogue
in all six languages.

Two related fixes fall out of this. The "Connected" highlight on the Smart
Home row compared the description against an English literal, so it only
ever lit up in English. And the Smart Home navigation tab was special-cased
to bypass the catalogue for want of a key; it now has one.
