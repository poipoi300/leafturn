# Pan, zoom and scroll evidence

The Leafturn reader ran under a private headless sway instance with a
1200 × 800 Wayland output at 100%, in a private `XDG_RUNTIME_DIR`. The reader's
`/proc/<pid>/environ` was checked for that directory and for the absence of
`DISPLAY` and `NIRI_SOCKET` before any input. Keys came from a virtual
keyboard and the wheel from a virtual pointer sending `axis_discrete` clicks,
as a real wheel does. `grim` captured each frame. Two 1800 × 2600 pages from
[make-book.py](make-book.py) were opened as a right-to-left book.

| Capture | Reader action |
| --- | --- |
| [Origin](origin.png) | Press **0** for actual size. The page starts at its top right, the edge a right-to-left reader approaches from. |
| [One notch](wheel-down.png) | Turn the wheel down once: one N-type step. The page moved about 632 px, a third of its vertical overflow, as three equal steps would. |
| [Zoomed](zoom-in.png) | Press **=**: the view is 20% closer. |
| [Reset](reset.png) | Press **Shift+R**: the zoom and displacement are cleared and the page sits centred, columns 2 to 7 of 9 here, as NeeView's cleared transform map leaves it. |

Measured in the same run, as the fraction of pixels that changed by more than
7 of 255 against the final frame:

- Three captures taken within about 100 ms of a notch still differed from the
  final frame in 1.6–2.0% of pixels, so the glide drew intermediate positions.
- **Shift+R** centred the page: the capture differs from the origin capture in
  3.7% of pixels.
- A notch with the right button held zoomed the view (4.2% of pixels differ).
- From the centred page, seven notches crossed the first page and turned to
  the second. The title still read page 1 after each of the first six.

The Windows replays for pan, zoom and scroll-then-turn are tracked in
[#80](https://github.com/poipoi300/leafturn/issues/80).
