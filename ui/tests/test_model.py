import sys
import unittest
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
        self.assertEqual(model.schedule_text({"schedule": s}), "Mon–Fri 09:00-17:00")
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
        self.assertEqual(rows, ["P: focus 1:01 (round 1/4)", "Soon starts in 5m"])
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
        self.assertEqual(rows[1], "→ lecture")
        self.assertIn("30m used", rows[2])
        self.assertIn("this week", rows[2])
        self.assertEqual(model.hud_rows({"item": {"name": "x"}, "status": {"type": "blocking"}}, now), [])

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
