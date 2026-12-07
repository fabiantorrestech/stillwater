"""The mouse wheel scrolls the page, never the value under the pointer.

GTK 3 lets dropdowns, number boxes (the ones with − and +) and sliders
take the wheel: scrolling down a long form changes whatever setting
passes under the pointer and stops the page from scrolling. That is both
annoying and risky (an allowance can be changed without noticing).

:func:`install` hooks every such widget as it is shown, in every window of
the process, so widgets added later are covered too. The wheel event skips
the widget's own handler and goes on to the scrolled page around it. To
change a value, click it, type, or use its − and + buttons.
"""

from __future__ import annotations

import gi

gi.require_version("Gtk", "3.0")
from gi.repository import GObject, Gtk  # noqa: E402

# Widgets that would otherwise change their value on the wheel.
_TYPES = (Gtk.SpinButton, Gtk.ComboBox, Gtk.Scale)
_installed = False


def _pass_on(widget: Gtk.Widget, _event: object) -> bool:
    # Skip the widget's own handler; returning False lets the event go on
    # to its parents (the scrolled window).
    widget.stop_emission_by_name("scroll-event")
    return False


def tame(widget: Gtk.Widget) -> None:
    """Make one widget let the wheel through (idempotent)."""
    if getattr(widget, "_sw_wheel_tamed", False):
        return
    widget._sw_wheel_tamed = True  # type: ignore[attr-defined]
    widget.connect("scroll-event", _pass_on)
    if isinstance(widget, Gtk.ComboBox):
        # A combo box's visible part is an inner button that takes the
        # wheel itself.
        widget.forall(tame)


def _on_map(*args: object) -> bool:
    # PyGObject passes the emitting widget among the arguments.
    for w in args:
        if isinstance(w, _TYPES):
            tame(w)
            break
    return True  # keep the hook


def install() -> None:
    """Hook every dropdown, number box and slider in this process."""
    global _installed
    if _installed:
        return
    _installed = True
    for t in _TYPES:
        GObject.add_emission_hook(t, "map", _on_map)
