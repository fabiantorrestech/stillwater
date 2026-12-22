"""What each colour of noise is good for: the "i" tips on the Noise page.

Two things are kept apart on purpose: what a noise covers well, which follows
from its sound, and what studies found, which is little. Sources:

* Focus: Nigg et al. 2024, meta-analysis, doi 10.1016/j.jaac.2023.12.014.
  White and pink noise helped a little with ADHD (g = 0.25) and hurt a little
  without it (g = -0.21); no studies of brown noise were found.
* Sleep: Capezuti et al. 2022, review of 34 studies, PubMed 34964434: no
  strong evidence. Basner et al. 2026, doi 10.1093/sleep/zsag001: 25 adults,
  pink noise at 50 dB, almost 19 minutes less REM sleep a night.
* 432 Hz: small studies of music only, e.g. PMC8023109.
"""

from __future__ import annotations

import re

_FOCUS = "small focus gain in people with ADHD, slightly worse focus in people without it."

# (words in the sound's name, best for, what research says)
_INFO: list[tuple[str, str, str]] = [
    ("white", "covering voices, typing and other sudden or high sounds. The brightest, hissiest one.",
     f"{_FOCUS} Weak evidence for sleep."),
    ("pink", "a softer all-round background, like steady rain. Covers voices with less hiss than white.",
     f"{_FOCUS} For sleep, one small 2026 lab study found less REM sleep with it on all night."),
    ("brown|red", "covering low rumble such as traffic, fans and engines, or when white noise sounds harsh. Deep, like a distant waterfall.",
     "a 2024 review found no focus studies of it. Popular, but untested."),
    ("gr[ae]y", "an even sound with no pitch standing out: it is tuned so that all of them seem equally loud.",
     "we found no studies of it. Go by what you like."),
    ("green", "a natural-sounding background, like a stream or wind: mostly middle pitches.",
     "we found no studies of it. Go by what you like."),
]


def info(name: str) -> str | None:
    """The tip for a sound, going by the colour in its name."""
    for words, best, research in _INFO:
        if re.search(rf"\b({words})\b", name, re.IGNORECASE):
            text = f"Best for: {best}\n\nResearch: {research}"
            if re.search(r"432\s*hz", name, re.IGNORECASE):
                text += "\n\n432 Hz boost: only small studies of music, none of noise. Treat it as a matter of taste."
            return text + "\n\nKeep it just loud enough to cover what bothers you."
    return None
