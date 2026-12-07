import sys
import unittest

import pytest
from datetime import datetime, timedelta, timezone
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

from stillwater_ui import model  # noqa: E402

NOW = datetime(2026, 12, 7, 10, 0, tzinfo=timezone.utc)


class Targets(unittest.TestCase):
    def test_split_and_join_round_trip(self):
        text = "reddit.com\nkw:casino\npreset:social, yt:@MrBeast\nexe:steam\nsteam\n# note\n\nflatpak:com.discordapp.Discord"
        t = model.split_targets(text)
        self.assertEqual(t.web, ["reddit.com"])
        self.assertEqual(t.keywords, ["casino"])
        self.assertEqual(t.presets, ["social"])
        self.assertEqual(t.channels, ["@MrBeast"])
        self.assertEqual(t.apps, ["exe:steam", "steam", "flatpak:com.discordapp.Discord"])
        item = model.new_item("x", t)
        again = model.split_targets(model.join_targets(item))
        self.assertEqual(again, t)

    def test_focus_puts_sites_in_allow(self):
        item = model.new_item("f", model.split_targets("docs.rs"), focus=True)
        self.assertEqual(item["kind"], "focus")
        self.assertEqual(item["web"]["allow"], ["docs.rs"])
        self.assertEqual(item["web"]["block"], [])

    def test_blocklist(self):
        text = "# c\n0.0.0.0 ads.example.com\n127.0.0.1 localhost\nreddit.com\n*.tiktok.com.\n::1 ip6-localhost\n"
        self.assertEqual(model.read_blocklist(text), ["ads.example.com", "reddit.com", "tiktok.com"])


class Building(unittest.TestCase):
    def test_quick_block_locks_until_end(self):
        item = model.quick_block("q", model.split_targets("x.com"), 90, NOW)
        self.assertEqual(item["ends_at"], "2026-12-07T11:30:00Z")
        self.assertEqual(item["lock"]["kind"], {"type": "until", "at": "2026-12-07T11:30:00Z"})

    def test_pomodoro(self):
        item = model.pomodoro("p", model.split_targets("x.com"), 25, 5, 4, NOW)
        self.assertEqual(item["ends_at"], "2026-12-07T11:55:00Z")
        self.assertEqual(model.cycle_phase(item, NOW + timedelta(minutes=31)), "Round 2 of 4 — focus, 24m left")
        self.assertEqual(model.cycle_phase(item, NOW + timedelta(minutes=26)), "Round 1 of 4 — break, 4m left")
        with self.assertRaises(ValueError):
            model.pomodoro("p", model.Targets(), 0, 5, 4, NOW)

    def test_weekly_and_locks(self):
        s = model.weekly(["mon", "tue", "wed", "thu", "fri"], ["09:00-17:00"])
        self.assertEqual(s["sat"], [])
        self.assertEqual(s["mon"], ["09:00-17:00"])
        self.assertEqual(model.schedule_text({"schedule": s}), "Mon–Fri 9:00 AM–5:00 PM")
        with self.assertRaises(ValueError):
            model.weekly(["mon"], ["9-5"])
        self.assertIsNone(model.lock_kind("none"))
        self.assertEqual(model.lock_kind("cooldown", wait_minutes=10)["kind"]["wait_secs"], 600)
        with self.assertRaises(ValueError):
            model.lock_kind("until")


class Display(unittest.TestCase):
    def test_status_text(self):
        self.assertEqual(model.status_text({"type": "blocking", "until": "2026-12-07T11:30:00.123456789Z"}, NOW), "Blocking — 1h 30m left")
        self.assertEqual(model.status_text({"type": "scheduled", "starts_in_minutes": 5}, NOW), "Starts in 5m")
        self.assertEqual(model.status_text({"type": "allowed", "remaining_secs": 600}, NOW), "Allowed — 10m left")
        self.assertEqual(model.status_text({"type": "disabled"}, NOW), "Off")

    def test_app_patterns(self):
        self.assertEqual(model.app_pattern_for("discord", "/opt/discord/Discord", None), "exe:Discord")
        self.assertEqual(model.app_pattern_for("x", "/usr/bin/x", "com.example.App"), "flatpak:com.example.App")
        self.assertEqual(model.app_pattern_for("blueman-applet", "/usr/bin/python3.12", None), "exe:blueman-applet")
        self.assertEqual(model.split_lines("a.com\n# c\n b.com, c.com"), ["a.com", "b.com", "c.com"])
        self.assertEqual(model.exceptions_text({"web": {"allow": ["a.com", "b.com"]}}), "a.com\nb.com")
        self.assertEqual(model.exceptions_text({"kind": "focus", "web": {"allow": ["a.com"]}}), "")

    def test_pomodoro_and_countdowns(self):
        from datetime import datetime, timezone
        t0 = datetime(2027, 1, 15, 8, 0, tzinfo=timezone.utc)
        item = model.pomodoro("p", model.split_targets("x.com"), 25, 5, 4, t0, long_break=15, long_every=2, auto_start=False)
        # 25+5+25+15+25+5+25 = 125 minutes
        self.assertEqual(model.parse_time(item["ends_at"]), t0.replace(hour=10, minute=5))
        self.assertEqual(item["schedule"]["started_rounds"], 1)
        c = {"round": 2, "rounds": 4, "phase": "waiting", "left_secs": 0}
        self.assertIn("press Start", model.cycle_text(c))
        views = [
            {"item": {"name": "P"}, "status": {"type": "scheduled"}, "cycle": {"round": 1, "rounds": 4, "phase": "work", "left_secs": 61}},
            {"item": {"name": "Soon"}, "status": {"type": "scheduled", "starts_in_minutes": 5}},
            {"item": {"name": "Later"}, "status": {"type": "scheduled", "starts_in_minutes": 50}},
        ]
        rows = model.countdown_rows(views, t0, 15)
        # Rules about to start no longer show in the readout.
        self.assertEqual(rows, ["P: focus 1:01 (round 1/4)"])
        from stillwater_ui.helper import wants_dnd

        self.assertTrue(wants_dnd([{"item": {"dnd": True}, "status": {"type": "blocking"}}]))
        self.assertFalse(wants_dnd([{"item": {"dnd": True}, "status": {}, "cycle": {"phase": "break"}}]))

    def test_stats_totals(self):
        from stillwater_ui import stats

        days = [{"date": "2027-01-14", "secs": {"site:a.com": 60, "app:code": 3600}}, {"date": "2027-01-15", "secs": {"site:a.com": 120}}]
        self.assertEqual(stats.totals(days), [("app:code", 3600), ("site:a.com", 180)])
        self.assertEqual(stats.label("app:code"), "code (app)")
        self.assertEqual(stats.fmt_hm(3660), "1h 01m")

    def test_week_intervals_autostart(self):
        from datetime import datetime
        start = datetime(2026, 12, 7).astimezone()  # a Monday, local
        item = {"enabled": False, "schedule": {"type": "always"}, "autostart": [{"type": "daily", "time": 23 * 60, "days": [0], "minutes": 120}]}
        self.assertEqual(model.week_intervals(item, start), [(0, 1380, 1440), (1, 0, 60)])
        self.assertEqual(model.parse_hhmm("09:30"), 570)
        self.assertIsNone(model.parse_hhmm("25:00"))

    def test_week_intervals(self):
        from datetime import datetime
        start = datetime(2026, 12, 7).astimezone()  # a Monday, local
        weekly = {"enabled": True, "schedule": {"type": "weekly", "mon": ["09:00-17:00"], "fri": ["22:00-02:00"]}}
        self.assertEqual(model.week_intervals(weekly, start), [(0, 540, 1020), (4, 1320, 1440), (5, 0, 120)])
        # Sunday night spills into nothing (next week); the previous Sunday spills into Monday.
        sun = {"schedule": {"type": "weekly", "sun": ["23:00-01:00"]}}
        self.assertEqual(model.week_intervals(sun, start), [(0, 0, 60), (6, 1380, 1440)])
        always = {"schedule": {"type": "always"}}
        self.assertEqual(len(model.week_intervals(always, start)), 7)
        self.assertEqual(model.week_intervals(dict(always, enabled=False), start), [])
        timed = {"schedule": {"type": "always"}, "created_at": model.iso(start.replace(hour=10)), "ends_at": model.iso(start.replace(hour=12))}
        self.assertEqual(model.week_intervals(timed, start), [(0, 600, 720)])
        self.assertEqual(model.week_kind({"allowance": {"type": "daily", "minutes": 5}, "prompt": {"wait_secs": 1}}), "allowance + prompt")

    def test_secs_units(self):
        self.assertEqual(model.split_secs(7200), (2, "hours"))
        self.assertEqual(model.split_secs(90), (90, "sec"))
        self.assertEqual(model.split_secs(172800), (2, "days"))
        self.assertEqual(model.split_secs(900, ("min", "hours")), (15, "min"))
        self.assertEqual(model.join_secs(3, "days"), 259200)
        self.assertEqual(model.fmt_secs(3 * 86400 + 7200), "3 d 2 h")
        self.assertEqual(model.fmt_secs(65), "1 min 05 s")

    def test_minutes_units(self):
        self.assertEqual(model.split_minutes(120), (2, "hours"))
        self.assertEqual(model.split_minutes(90), (90, "min"))
        self.assertEqual(model.join_minutes(3, "hours"), 180)

    def test_hud_rows(self):
        from datetime import datetime, timezone
        now = datetime(2026, 12, 7, 10, 0, tzinfo=timezone.utc)
        view = {
            "item": {"name": "YouTube", "allowance": {"type": "daily", "minutes": 120, "period": "week"}},
            "status": {"type": "allowed", "remaining_secs": 300},
            "used_secs": 1800,
            "session": {"until": "2026-12-07T10:05:00Z", "intent": "lecture"},
        }
        rows = model.hud_rows(view, now)
        self.assertEqual(rows[0], "YouTube: 5:00 left in this visit")
        self.assertEqual(rows[1], "\x01→ lecture")
        self.assertIn("30m used", rows[2])
        self.assertIn("this week", rows[2])
        self.assertEqual(model.hud_rows({"item": {"name": "x"}, "status": {"type": "blocking"}}, now), [])
        # Without a visit: only while in use and only for a time limit.
        idle = dict(view, session=None)
        self.assertEqual(model.hud_rows(idle, now), [])
        self.assertIn("1h 30m left this week", " ".join(model.hud_rows(dict(idle, in_use=True), now)))
        free = {"item": {"name": "f", "allowance": {"type": "unlimited"}}, "status": {"type": "unlimited"}, "in_use": True}
        self.assertEqual(model.hud_rows(free, now), [])

    def test_hud_markup(self):
        cfg = dict(model.HUD_DEFAULTS, font_size=14, intent_size=20, intent_style="italic", text_color="#ffffff", intent_color="bad")
        m = model.hud_markup(["YouTube: 5m used", "→ a <lecture> & notes"], cfg)
        self.assertIn('size="14336"', m)
        self.assertIn('size="20480"', m)
        self.assertIn('style="italic"', m)
        self.assertNotIn('weight="bold"', m)
        self.assertIn("#ffffff", m)
        self.assertIn("#7cc4ae", m)  # bad colour falls back
        self.assertIn("a &lt;lecture&gt; &amp; notes", m)
        self.assertNotIn("lecture", model.hud_markup(["→ lecture"], dict(cfg, show_intent=False)))

    def test_lists(self):
        self.assertEqual(model.list_name("  My Adult List! "), "my-adult-list")
        self.assertEqual(model.list_status({"downloading": True}), "downloading…")
        self.assertIn("not downloaded yet", model.list_status({"error": "boom"}))
        self.assertIn("1,500 entries", model.list_status({"entries": 1500, "updated_at": "2026-12-06T10:00:00Z"}))

    def test_lock_durations(self):
        self.assertEqual(model.duration_minutes("10m"), 10)
        self.assertEqual(model.duration_minutes("1d"), 1440)
        self.assertEqual(model.duration_minutes("custom", 90, "minutes"), 90)
        self.assertEqual(model.duration_minutes("custom", 1.5, "hours"), 90)
        self.assertEqual(model.duration_minutes("custom", 3, "days"), 4320)
        with self.assertRaises(ValueError):
            model.duration_minutes("custom", 31, "days")
        with self.assertRaises(ValueError):
            model.duration_minutes("custom", 0, "minutes")
        self.assertEqual(model.fmt_minutes(1440), "1d")
        self.assertEqual(model.fmt_minutes(1500), "1d 1h")

    def test_clock_styles(self):
        t = datetime(2026, 12, 7, 13, 5)
        self.assertEqual(model.fmt_time_of_day(t, False), "1:05 PM")
        self.assertEqual(model.fmt_time_of_day(t, True), "13:05")
        self.assertEqual(model.fmt_time_of_day(datetime(2026, 12, 7, 0, 30), False), "12:30 AM")
        self.assertEqual(model.fmt_time_of_day(datetime(2026, 12, 7, 12, 0), False), "12:00 PM")

    def test_summary_and_elapsed(self):
        item = model.new_item("x", model.split_targets("reddit.com\nkw:casino\nexe:steam"))
        self.assertEqual(model.summary(item), "reddit.com, “casino”, steam")
        item["created_at"] = "2026-12-07T09:15:00Z"
        self.assertEqual(model.elapsed_text(item, NOW), "Running for 45m")

    def test_templates(self):
        root = Path(__file__).resolve().parents[2] / "data" / "templates"
        ts = model.load_templates(root)
        self.assertTrue(ts, "templates missing")
        for t in ts:
            model.split_targets("\n".join(t["targets"]))


if __name__ == "__main__":
    unittest.main()


def test_protection_levels():
    s = {"extension_enforcement": True}
    assert model.protection_level(s) == "basic"
    s = model.with_protection_level(s, "maximum")
    assert model.protection_level(s) == "maximum"
    s["family_dns"] = False
    assert model.protection_level(s) == "custom"
    assert model.protection_level({}) == "none"
    assert model.parse_name_list("Steam, thunderbird steam") == ["steam", "thunderbird"]


def test_writer_helpers():
    from datetime import datetime, timezone

    from stillwater_ui import writer

    assert writer.count_words("one two  three\nfour") == 4
    frac, label = writer.progress("words", 4, "a b", 0)
    assert frac == 0.5 and label == "2 / 4 words"
    frac, _ = writer.progress("minutes", 10, "", 600)
    assert frac == 1.0
    assert writer.file_name("My/essay?", datetime(2026, 12, 7, 9, 5)) == "2026-12-07 0905 Myessay.txt"
    item = writer.writer_item("words", 500, 90, datetime(2026, 12, 7, 9, 0, tzinfo=timezone.utc))
    assert item["kind"] == "focus" and item["monk_apps"] and item["writer"]
    assert item["apps"] == ["class:stillwater-writer"]
    assert item["lock"]["kind"]["type"] == "until"


def test_rolling_allowance_text():
    item = model.new_item("x", model.Targets(web=["a.com"]))
    item["allowance"] = {"type": "rolling", "minutes": 30, "hours": 3}
    assert "in any 3 h" in model.schedule_text(item)


def test_password_lock_kind():
    lk = model.lock_kind("password", password="secret1")
    assert lk == {"kind": {"type": "password", "new_password": "secret1"}}
    assert model.lock_text({"kind": {"type": "password", "phc": "x"}}) == "Your password"


def test_time_text_follows_clock_style():
    assert model.fmt_hm(0, False) == "12:00 AM"
    assert model.fmt_hm(13 * 60 + 5, False) == "1:05 PM"
    assert model.fmt_hm(13 * 60 + 5, True) == "13:05"
    assert model.fmt_range("22:30-23:59", False) == "10:30 PM–11:59 PM"
    assert model.fmt_range("09:00-17:00", True) == "09:00–17:00"
    assert model.fmt_range("00:00-24:00", False) == "all day"


def test_parse_time_text():
    assert model.parse_time_text("9") == 540
    assert model.parse_time_text("9pm") == 21 * 60
    assert model.parse_time_text("12am") == 0
    assert model.parse_time_text("12:30 PM") == 12 * 60 + 30
    assert model.parse_time_text("21:30") == 21 * 60 + 30
    assert model.parse_time_text("noon") == 720
    assert model.parse_time_text("13pm") is None
    assert model.parse_time_text("25:00") is None


def test_per_day_slots():
    s = model.weekly_slots({"sat": [(0, 120), (300, 330), (22 * 60 + 30, 23 * 60 + 59)], "mon": [(540, 1020)]})
    assert s["sat"] == ["00:00-02:00", "05:00-05:30", "22:30-23:59"]
    assert s["mon"] == ["09:00-17:00"]
    assert s["sun"] == []
    # Midnight as an end runs to the end of the day; 0 to 0 is the whole day.
    assert model.make_range(22 * 60, 0) == "22:00-24:00"
    assert model.make_range(0, 0) == "00:00-24:00"
    # Past midnight.
    assert model.make_range(23 * 60, 60) == "23:00-01:00"
    with pytest.raises(ValueError):
        model.make_range(600, 600)
    with pytest.raises(ValueError):
        model.weekly_slots({})
    text = model.week_text(s, clock_24h=False)
    assert text == ["Mon 9:00 AM–5:00 PM", "Sat 12:00 AM–2:00 AM, 5:00 AM–5:30 AM, 10:30 PM–11:59 PM"]


def test_week_text_groups_days_with_the_same_slots():
    s = model.weekly(["mon", "tue", "wed", "thu", "fri"], ["09:00-12:00", "13:00-17:00"])
    s["sat"] = ["10:00-11:00"]
    assert model.week_text(s, clock_24h=True) == ["Mon–Fri 09:00–12:00, 13:00–17:00", "Sat 10:00–11:00"]


def test_impossible_allowances_are_refused():
    with pytest.raises(ValueError, match="24 hours a day"):
        model.check_allowance({"type": "daily", "minutes": 30 * 60, "period": "day"})
    with pytest.raises(ValueError, match="168 hours a week"):
        model.check_allowance({"type": "daily", "minutes": 200 * 60, "period": "week"})
    model.check_allowance({"type": "daily", "minutes": 1440, "period": "day"})  # odd but valid; old rules have it
    model.check_allowance({"type": "daily", "minutes": 100 * 60, "period": "week"})
    model.check_allowance({"type": "daily", "minutes": 744 * 60, "period": "month"})
    with pytest.raises(ValueError):
        model.check_allowance({"type": "rolling", "minutes": 200, "hours": 3})
    with pytest.raises(ValueError):
        model.check_allowance({"type": "rotate", "allowed_minutes": 1000, "blocked_minutes": 1000})
    model.check_allowance({"type": "unlimited"})
    model.check_allowance({"type": "none"})


def test_long_prompt_waits_are_kept_not_capped():
    p = {"wait_secs": 5 * 86400 + 1, "cooldown_secs": 0, "max_minutes": 15}
    model.check_prompt(p)
    with pytest.raises(ValueError):
        model.check_prompt(dict(p, wait_secs=8 * 86400))


def test_monk_mode_editing_keeps_apps_and_extras():
    item = {
        "kind": "focus",
        "web": {"block": [], "allow": ["docs.python.org"], "keywords": ["casino"], "presets": [], "youtube_channels": [], "youtube_allow": []},
        "apps": ["exe:code", "exe:gnome-terminal"],
    }
    text = model.join_targets(item, allowlist=True)
    again = model.new_item("x", model.split_targets(text), focus=True)
    assert again["web"]["allow"] == ["docs.python.org"]
    assert again["apps"] == ["exe:code", "exe:gnome-terminal"]
    assert again["web"]["keywords"] == ["casino"]


def test_unlimited_allowance_text():
    assert "allowed" in model.schedule_text({"allowance": {"type": "unlimited"}})


def test_writer_session_ends_when_its_block_finishes():
    from stillwater_ui.writer import session_alive

    class C:
        def __init__(self, items):
            self.items = items

        def status(self):
            return {"items": self.items, "now": model.iso(datetime.now(timezone.utc))}

    future = model.iso(datetime.now(timezone.utc) + timedelta(minutes=5))
    past = model.iso(datetime.now(timezone.utc) - timedelta(minutes=5))
    live = {"item": {"id": 7, "writer": True, "ends_at": future}, "status": {"type": "blocking"}}
    assert session_alive(C([live]), 7) is True
    assert session_alive(C([dict(live, status={"type": "finished"})]), 7) is False
    assert session_alive(C([{"item": {"id": 7, "writer": True, "ends_at": past}, "status": {"type": "blocking"}}]), 7) is False
    assert session_alive(C([]), 7) is False


def test_allowed_status_without_a_budget():
    assert model.status_text({"type": "allowed"}, datetime.now(timezone.utc)) == "Allowed"


def test_focus_session_stacks_lists_and_rules():
    a = model.split_targets("reddit.com\nexe:steam")
    b = model.split_targets("reddit.com\nkw:casino\npreset:social")
    both = model.combine_targets([a, b])
    assert both.web == ["reddit.com"]
    assert both.apps == ["exe:steam"]
    assert both.keywords == ["casino"]
    assert both.presets == ["social"]
    views = [
        {"item": {"id": 1, "kind": "blocker", "name": "Mine"}},
        {"item": {"id": 2, "kind": "focus", "name": "Monk"}},
        {"item": {"id": 3, "kind": "blocker", "writer": True, "name": "W"}},
        {"item": {"id": 4, "kind": "blocker", "ends_at": "2030-01-01T00:00:00Z", "name": "Quick"}},
    ]
    assert [r["id"] for r in model.stackable_rules(views)] == [1]
def test_unlimited_status():
    assert model.status_text({"type": "unlimited"}, datetime.now(timezone.utc)) == "Allowed — no time limit"


def test_session_names_stay_short():
    assert model.session_name([]) == "Focus session"
    assert model.session_name(["Social media", "Gaming"]) == "Social media + Gaming"
    long = model.session_name(["a" * 100, "b" * 60, "c" * 60])
    assert long == "a" * 100 + " + 2 more"
    assert len(model.session_name(["x" * 200] * 5)) <= 200


def test_dates_replace_the_routine():
    s = model.weekly_slots({"mon": [(540, 1020)]}, {"2027-12-25": [], "2027-12-31": [(540, 720), (1320, 120)]})
    assert s["dates"] == {"2027-12-25": [], "2027-12-31": ["09:00-12:00", "22:00-02:00"]}
    # One-off dates only.
    assert model.weekly_slots({}, {"2027-03-01": [(600, 660)]})["mon"] == []
    with pytest.raises(ValueError):
        model.weekly_slots({}, {"2027-03-01": []})
    text = model.week_text(s, clock_24h=False)
    assert "Sat 25 Dec 2027 off" in text
    assert "Fri 31 Dec 2027 9:00 AM–12:00 PM, 10:00 PM–2:00 AM" in text


def test_week_view_uses_dates():
    start = datetime(2027, 12, 20).astimezone()  # a Monday
    item = {"enabled": True, "schedule": {"type": "weekly", **{d: ["09:00-10:00"] for d in model.DAYS}, "dates": {"2027-12-22": [], "2027-12-23": ["13:00-14:00"]}}}
    got = model.week_intervals(item, start)
    assert (2, 540, 600) not in got  # Wednesday is a day off
    assert (3, 780, 840) in got and (3, 540, 600) not in got  # Thursday has its own time
    assert (0, 540, 600) in got


def test_lock_text_for_combined_locks():
    assert model.lock_text(None) == "No lock"
    assert model.lock_text({"kind": {"type": "friend"}}) == "Friend password"
    combo = {"kinds": [{"type": "friend"}, {"type": "cooldown", "wait_secs": 1800}, {"type": "code", "length": 64}], "hold_while_active": True}
    assert model.lock_text(combo) == "All of: friend password + cooldown (30m wait) + random code (64 characters), never while in force"


def test_first_day_of_the_week(monkeypatch):
    monkeypatch.setattr(model, "WEEK_START", 6)  # Sunday
    assert model.days_in_order()[0] == "sun"
    wed = datetime(2027, 12, 22, 15, 0).astimezone()
    start = model.week_start(wed)
    assert start.weekday() == 6 and start.day == 19
    item = {"enabled": True, "schedule": {"type": "weekly", **{d: [] for d in model.DAYS}, "sun": ["09:00-10:00"], "mon": ["11:00-12:00"]}}
    got = model.week_intervals(item, start)
    assert (0, 540, 600) in got  # Sunday is the first column now
    assert (1, 660, 720) in got


def test_week_pieces_are_coloured_by_what_happens():
    start = datetime(2027, 12, 20).astimezone()  # Monday
    week = {"type": "weekly", **{d: [] for d in model.DAYS}, "mon": ["09:00-17:00"]}
    blocked = {"enabled": True, "schedule": week, "allowance": {"type": "none"}}
    assert model.week_pieces(blocked, start) == [(0, 540, 1020, "blocked")]
    limited = dict(blocked, allowance={"type": "daily", "minutes": 20, "period": "day"},
                   allowance_during={**{d: [] for d in model.DAYS}, "mon": ["13:00-15:00"]})
    assert model.week_pieces(limited, start) == [(0, 540, 780, "blocked"), (0, 780, 900, "allowance"), (0, 900, 1020, "blocked")]
    prompted = dict(limited, prompt={"wait_secs": 30})
    # A time limit with a prompt is still a time limit (the stricter part).
    assert (0, 780, 900, "allowance") in model.week_pieces(prompted, start)
    only_prompt = dict(blocked, allowance={"type": "unlimited"}, prompt={"wait_secs": 30})
    assert model.week_pieces(only_prompt, start) == [(0, 540, 1020, "prompt")]
    open_ = dict(blocked, allowance={"type": "unlimited"})
    assert model.week_pieces(open_, start) == [(0, 540, 1020, "open")]



def test_readout_template_drops_empty_lines():
    now = datetime(2026, 12, 7, 10, 0, tzinfo=timezone.utc)
    view = {
        "item": {"name": "Socials", "allowance": {"type": "daily", "minutes": 60, "period": "day"}, "prompt": {"per_day": 6}},
        "status": {"type": "allowed", "remaining_secs": 900}, "used_secs": 600, "in_use": True,
        "interval_ends": "2026-12-07T10:45:00Z", "sessions_left": 4,
        "reentry": {"entries_today": 2, "next_wait_secs": 180},
    }
    rows = model.render_readout(view, model.DEFAULT_READOUT, now)
    assert rows == ["10m used · 50m left today", "45m left in this interval", "4 visits left today"]
    # A line with an empty placeholder is left out; a stray brace shows as typed.
    assert model.render_readout(dict(view, interval_ends=None), "{interval_left} left · {visits_left} visits", now) == []
    assert model.render_readout(view, "{used", now) == ["{used"]
    custom = "{rule}\n\n[{entries_today} in, next wait {next_wait}]\nIntent: {intent}\nunknown {nope} stays"
    rows = model.render_readout(view, custom, now)
    assert rows == ["Socials", "[2 in, next wait 3m]", "unknown {nope} stays"]


def test_clicks_map_to_slots_and_gaps():
    from datetime import date
    s = {"type": "weekly", **{d: [] for d in model.DAYS}, "mon": ["00:00-04:30", "21:00-24:00"], "sun": ["22:00-02:00"],
         "dates": {"2027-12-21": ["10:00-11:00"]}}
    mon = date(2027, 12, 20)
    assert model.source_at(s, mon, 60) == ("sun", "22:00-02:00")  # Sunday night spills over
    assert model.source_at(s, mon, 200) == ("mon", "00:00-04:30")
    assert model.gap_at(s, mon, 600) == (270, 1260)
    assert model.gap_at(s, mon, 100) is None
    tue = date(2027, 12, 21)
    assert model.source_at(s, tue, 630) == ("2027-12-21", "10:00-11:00")
    assert model.gap_at(s, tue, 0) == (0, 600)


def test_pattern_for_a_browsed_program(tmp_path):
    assert model.pattern_for_file("/opt/Obsidian-1.5.AppImage") == "exe:Obsidian-1.5.AppImage"
    d = tmp_path / "x.desktop"
    d.write_text("[Desktop Entry]\nName=Steam\nExec=/usr/games/steam %U\n")
    assert model.pattern_for_file(str(d)) == "exe:steam"
    f = tmp_path / "d.desktop"
    f.write_text("[Desktop Entry]\nName=Discord\nExec=/usr/bin/flatpak run --branch=stable com.discordapp.Discord\n")
    assert model.pattern_for_file(str(f)) == "flatpak:com.discordapp.Discord"



def test_browsed_snap_launcher_names_the_program(tmp_path):
    d = tmp_path / "firefox.desktop"
    d.write_text('[Desktop Entry]\nExec=env BAMF_DESKTOP_FILE_HINT=/var/lib/snapd/desktop/applications/firefox.desktop /snap/bin/firefox %u\n')
    assert model.pattern_for_file(str(d)) == "exe:firefox"
    q = tmp_path / "q.desktop"
    q.write_text('[Desktop Entry]\nExec="/opt/My App/myapp" --flag %F\n')
    assert model.pattern_for_file(str(q)) == "exe:myapp"


def test_pass2_fixes():
    # Commas inside keywords and titles are kept; domains still split.
    t = model.split_targets("kw:buy now, pay later\ntitle:Netflix, Inc\nreddit.com, x.com")
    assert t.keywords == ["buy now, pay later"]
    assert t.apps == ["title:Netflix, Inc"]
    assert t.web == ["reddit.com", "x.com"]
    # Pomodoro keeps Monk mode.
    p = model.pomodoro("p", model.split_targets("docs.rs"), 25, 5, 2, datetime.now(timezone.utc), focus=True)
    assert p["kind"] == "focus" and p["web"]["allow"] == ["docs.rs"]
    # A timer callback that fails keeps running.
    calls = []

    @model.keep_timer
    def tick():
        calls.append(1)
        raise AttributeError("boom")

    assert tick() is True and calls == [1]
