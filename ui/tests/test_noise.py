"""The focus noise player's rules (no sound device or display needed)."""

import pytest

pytest.importorskip("gi")

from stillwater_ui import noise, noiseinfo
from stillwater_ui.noise import GENERATED, check_key, following, neighbour, parse_percent, step_volume, tracks_in


def test_tracks_are_the_folders_sounds_in_name_order_or_generated(tmp_path):
    for n in ("rain.mp3", "Cafe.OGG", "notes.txt", "brook.flac"):
        (tmp_path / n).touch()
    (tmp_path / "folder.mp3").mkdir()
    assert [t.name for t in tracks_in(tmp_path)] == ["brook", "Cafe", "rain"]
    assert tracks_in(tmp_path / "missing") == GENERATED


@pytest.mark.parametrize("volume, direction, step, want", [(40, 1, 5, 45), (40, -1, 5, 35), (43, 1, 5, 45), (43, -1, 5, 40), (43, 1, 10, 50), (100, 1, 5, 100), (0, -1, 5, 0), (90, 1, 30, 100), (7, 1, 1, 8)])
def test_volume_steps_to_the_next_multiple(volume, direction, step, want):
    assert step_volume(volume, direction, step) == want


@pytest.mark.parametrize("text, want", [("80", 80), ("80%", 80), (" 7 % ", 7), ("250", 100), ("-3", 0), ("62.6", 63), ("", None), ("loud", None), ("inf", None), ("nan", None)])
def test_typed_volumes(text, want):
    assert parse_percent(text) == want


def test_what_follows_a_file(tmp_path):
    (tmp_path / "a.mp3").touch()
    (tmp_path / "b.mp3").touch()
    t = tracks_in(tmp_path)
    assert following(t, 0, False) == 1
    assert following(t, 1, False) is None
    assert following(t, 0, True) == 0  # loops the one you chose
    assert following(t, 0, False, {"b.mp3"}) is None


def test_next_and_previous_go_round_the_ticked_sounds():
    t = GENERATED  # white, pink, brown
    assert [neighbour(t, i, +1, []) for i in range(3)] == [1, 2, 0]
    assert [neighbour(t, i, -1, []) for i in range(3)] == [2, 0, 1]
    assert neighbour(t, 0, +1, ["gen:pink-noise"]) == 2
    assert neighbour(t, 1, -1, ["gen:pink-noise"]) == 0  # from an unticked one
    assert neighbour(t, 0, +1, ["gen:pink-noise", "gen:red-noise"]) == 0
    assert neighbour(t, 0, +1, [x.id for x in t]) == 0


def test_tips_go_by_the_colour_in_the_name():
    names = ["Brown noise", "Gray noise", "Grey Noise", "green noise", "White noise", "Pink noise"]
    assert all(noiseinfo.info(n) for n in names)
    assert "432" not in noiseinfo.info("Pink noise")
    assert "432 Hz" in noiseinfo.info("Pink Noise (Soft, 432hz boost)")
    assert noiseinfo.info("Rain, recorded in Whitehall") is None


def test_shortcuts_need_a_real_modifier():
    assert check_key("<Primary><Alt>p") is None
    assert check_key("<Super>F9") is None
    assert check_key("p")
    assert check_key("<Shift>p")
    assert check_key("nonsense!")
    assert check_key("<Primary>Alt_L")  # modifiers alone


def test_settings_survive_a_restart(tmp_path, monkeypatch):
    monkeypatch.setenv("XDG_CONFIG_HOME", str(tmp_path))
    monkeypatch.setattr(noise, "Hotkeys", _NoKeys)
    monkeypatch.setattr(noise, "default_folder", lambda: tmp_path)
    n = noise.Noise()
    assert n.cfg["media_keys"] is False and not n.playing
    n.set_step(10)
    n.step(+1)
    n.select(1)
    n.set_media_keys(True)
    n.set_ticked("gen:red-noise", False)
    n.set_key("volume_up_key", "<Primary><Alt>Up")
    assert n.media is None  # nothing played yet: the keys stay with your music
    n.close()
    again = noise.Noise()
    assert (again.cfg["volume"], again.cfg["step"], again.track.name, again.cfg["media_keys"]) == (50, 10, "Pink noise", True)
    assert again.cfg["skip"] == ["gen:red-noise"]
    again.next()
    assert again.track.name == "White noise"
    assert again.cfg["volume_up_key"] == "<Primary><Alt>Up"
    again.close()


class _NoKeys:
    def set(self, _wanted):
        return []

    def clear(self):
        pass
