"""Scratch tests for pipeline_checks.check_work_guard (check 14); the live test file is not edited."""
import os, sqlite3, sys, unittest
sys.path.insert(0, os.path.expanduser("~/.config/kads/zene/scripts"))
import pipeline_checks as pc
import test_pipeline_checks as tpc

HOME = sys.argv.pop(1)


class WorkGuard(unittest.TestCase):
    def setUp(self):
        self.db = sqlite3.connect(":memory:")
        self.db.row_factory = sqlite3.Row
        self.db.executescript(tpc.SCHEMA)

    def ctx(self, since="2026-11-16T00:00:00Z", now="2026-11-28T00:00:00Z"):
        return pc.Ctx(self.db, since, now)

    def sess(self, start, end, account="work"):
        self.db.execute("insert into sessions (unit, lane, role, purpose, account, model, adapter, started, finished, state) "
                        "values ('u','L','fix','fix',?,'m','x',?,?,'done')", (account, start, end))

    def sample(self, window, used, resets, at, account="work"):
        self.db.execute("insert into quota_samples (account, window, used_pct, resets_at, observed_at, source) "
                        "values (?,?,?,?,?,'t')", (account, window, used, resets, at))

    def test_skip_without_protect(self):
        r = pc.check_work_guard(self.ctx(), kads_home=os.path.expanduser("~/.config/kads/zene"))
        self.assertEqual(r["status"], "SKIP")

    def test_session_in_a_window_overlapping_protected_hours_fails(self):
        # Mon 11-23: window 06:00-11:00 overlaps 09:00; a session 06:10-08:30 used it.
        self.sample("five_hour", 30, "2026-11-23T11:00:00.300Z", "2026-11-23T06:20:00Z")
        self.sess("2026-11-23T06:10:00Z", "2026-11-23T08:30:00Z")
        r = pc.check_work_guard(self.ctx(), kads_home=HOME)
        self.assertEqual((r["status"], r["slug"], r["id"]), ("FAIL", "work-guard-five-hour", 14))
        self.assertIn("overlaps protected hours", r["evidence"][0])

    def test_session_in_a_window_ending_before_protected_hours_passes(self):
        # Window 03:00-08:00, session 04:30-07:30; owner's own window 09:30-14:30 has no session.
        self.sample("five_hour", 30, "2026-11-23T08:00:00Z", "2026-11-23T04:40:00Z")
        self.sample("five_hour", 10, "2026-11-23T14:30:00Z", "2026-11-23T09:40:00Z")
        self.sess("2026-11-23T04:30:00Z", "2026-11-23T07:30:00Z")
        self.sess("2026-11-23T17:05:00Z", "2026-11-23T19:00:00Z", account="personal")
        r = pc.check_work_guard(self.ctx(), kads_home=HOME)
        self.assertEqual(r["status"], "PASS", r)

    def test_weekly_99_before_the_last_protected_hour_fails(self):
        # Reset Wed 11-25 00:00; last protected hour ends Tue 17:00. 99% on Tue 15:00 fails.
        self.sample("seven_day", 99, "2026-11-25T00:00:00Z", "2026-11-24T15:00:00Z")
        r = pc.check_work_guard(self.ctx(), kads_home=HOME)
        self.assertEqual((r["status"], r["slug"]), ("FAIL", "work-guard-weekly"))
        self.db.execute("delete from quota_samples")
        # Tue 18:00 is after it: pass.
        self.sample("seven_day", 99, "2026-11-25T00:00:00Z", "2026-11-24T18:00:00Z")
        self.assertEqual(pc.check_work_guard(self.ctx(), kads_home=HOME)["status"], "PASS")

    def test_intervals_follow_the_london_clock(self):
        rules = [{"days": "Mon-Fri", "from": "09:00", "to": "17:00", "tz": "Europe/London"}]
        from datetime import datetime, timezone
        iv = pc.protected_intervals(rules, datetime(2026, 3, 30, tzinfo=timezone.utc), datetime(2026, 3, 31, tzinfo=timezone.utc))
        self.assertEqual(iv[0][0], datetime(2026, 3, 30, 8, tzinfo=timezone.utc))
        iv = pc.protected_intervals(rules, datetime(2026, 11, 21, tzinfo=timezone.utc), datetime(2026, 11, 24, tzinfo=timezone.utc))
        self.assertEqual([s.day for s, _ in iv], [23])


if __name__ == "__main__":
    unittest.main(verbosity=1)
