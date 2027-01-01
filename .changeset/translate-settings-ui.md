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

Several translations were wider than their fixed single-line boxes and were
cut off with an ellipsis. The boxes that hold a sentence (the Smart Home
empty state, the camera blur hint) now take two lines, the two buttons that
were a fixed width (the camera offline badge, Select All) size themselves to
their label, and the copy that was simply too long was shortened. The unpair
row's value was cut in English too, not just in translation.
