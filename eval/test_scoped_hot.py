import unittest

import scoped_hot as s

U = s.Use


def d(prompt, task="r@b", judged=True, used=False, no_gain=False, block=900, strict=None, named=False):
    return dict(session=prompt[0], prompt=prompt, task=task, judged=judged, used=used, no_gain=no_gain, block=block,
                strict=used if strict is None else strict, named=named)


class Keys(unittest.TestCase):
    def test_a_trunk_branch_or_no_repo_is_never_a_task(self):
        for b in ("main", "master", "", None, "HEAD"):
            self.assertIsNone(s.task_of("example.com/acme/app", b))
        self.assertIsNone(s.task_of(None, "feature"))
        self.assertEqual(s.task_of("example.com/acme/app", "feature"), "example.com/acme/app@feature")

    def test_a_rename_keeps_the_task(self):
        alias = {("r", "tmp-name"): "real-name", ("r", "real-name"): "real-name"}
        self.assertEqual(s.task_of("r", "tmp-name", alias), "r@real-name")

    def test_a_gone_worktree_folds_to_its_root(self):
        self.assertEqual(s.worktree("/home/u/orca/workspaces/app/fox/src/lib"), "/home/u/orca/workspaces/app/fox")
        self.assertEqual(s.worktree("/home/u/Code/app"), "/home/u/Code/app")

    def test_windows_split_at_compactions(self):
        self.assertEqual([s.window_of(t, [100, 200]) for t in (50, 100, 150, 250)], [0, 1, 1, 2])


class Levels(unittest.TestCase):
    uses = sorted([U(10, "s1", "r/a", "r@b", "/w/fox", "r"), U(20, "s2", "r/a", "r@b", "/w/fox", "r"),
                   U(30, "s3", "r/c", "r@x", "/w/fox", "r"), U(40, "s4", "global/g", "q@y", "/w/owl", "q"),
                   U(50, "s5", "r/d", "r@b", "/w/fox", "r"), U(60, "s9", "r/e", "r@b", "/w/fox", "r")])

    def test_only_other_sessions_before_the_start_count(self):
        got = s.earlier(self.uses, "s9", 60)
        self.assertEqual([u.session for u in got], ["s1", "s2", "s3", "s4", "s5"])
        self.assertEqual([u.session for u in s.earlier(self.uses, "s5", 70)], ["s1", "s2", "s3", "s4", "s9"])

    def test_each_level_keys_its_own_place(self):
        lv = s.levels(s.earlier(self.uses, "s9", 60), "r@b", "/w/fox", "r")
        self.assertEqual(lv["task"], ["r/a", "r/d"], "two sessions beat one later session")
        self.assertEqual(lv["folder"], ["r/a", "r/d", "r/c"])
        self.assertEqual(lv["repo"], ["r/a", "r/d", "r/c"])
        self.assertEqual(lv["global"], ["global/g"])
        self.assertEqual(s.levels(self.uses, None, None, None), dict(task=[], folder=[], repo=[], **{"global": ["global/g"]}))

    def test_scope_skips_handoff_records_and_other_repos(self):
        p = ["r/", "builtin/-w-app/", "global/"]
        self.assertTrue(s.in_scope("r/a", p))
        self.assertTrue(s.in_scope("builtin/-w-app/m", p))
        self.assertFalse(s.in_scope("r/handoffs/feature", p))
        self.assertFalse(s.in_scope("q/a", p))


class Choose(unittest.TestCase):
    ranked = dict(task=["r/a", "r/b"], folder=["r/b", "r/c"], repo=["r/c", "r/d", "r/e"], **{"global": ["global/g"]})

    def test_the_cascade_fills_in_level_order_without_repeats(self):
        got = s.choose(self.ranked, "cascade", set(), lambda a: dict(address=a))
        self.assertEqual([(c["address"], c["level"]) for c in got], [("r/a", "task"), ("r/b", "task"), ("r/c", "folder")])

    def test_the_ledger_and_unusable_memories_are_skipped(self):
        got = s.choose(self.ranked, "cascade", {"r/a"}, lambda a: None if a == "r/c" else dict(address=a))
        self.assertEqual([c["address"] for c in got], ["r/b", "r/d", "r/e"])
        self.assertEqual(s.choose(self.ranked, "task", {"r/a", "r/b"}, lambda a: dict(address=a)), [])


class Judging(unittest.TestCase):
    def test_no_gain_is_a_later_delivery_in_the_window_or_a_record_naming_it(self):
        given = [(5, 0, "r/a"), (50, 1, "r/a"), (20, 0, "r/b")]
        self.assertFalse(s.no_gain("r/a", 10, 0, given, []), "earlier and other-window deliveries do not count")
        self.assertTrue(s.no_gain("r/b", 10, 0, given, []))
        self.assertTrue(s.no_gain("r/c-notes", 10, 0, given, ["see c-notes for the plan"]))
        self.assertFalse(s.no_gain("r/c-notes", 10, 0, given, ["see c-notes-old"]))

    def test_used_needs_the_file_name_or_an_identifier_the_prompt_lacks(self):
        self.assertTrue(s.used("read build-notes first", "go", [], "r/build-notes"))
        self.assertFalse(s.used("read build-notes-v2", "go", [], "r/build-notes"))
        self.assertTrue(s.used("open src/app.py", "go", ["src/app.py"], "r/x"))
        self.assertFalse(s.used("open src/app.py", "fix src/app.py", ["src/app.py"], "r/x"))

    def test_after_of_serializes_tool_inputs_like_the_binary(self):
        t = dict(groups=[dict(text=["done"])], tools=[("Read", {"file_path": "/w/a.py"})])
        self.assertEqual(s.after_of(t), 'done\n{"file_path":"/w/a.py"}')

    def test_a_flag_hides_until_a_rewrite_or_14_days(self):
        flags = {"r/a": [1000]}
        self.assertTrue(s.flagged(flags, "r/a", 2000, 500))
        self.assertFalse(s.flagged(flags, "r/a", 2000, 1500), "the file changed after the flag")
        self.assertFalse(s.flagged(flags, "r/a", 1000 + s.h.FLAG_MS, 500))


class Summary(unittest.TestCase):
    def test_the_bar_counts_only_net_judged_deliveries(self):
        ds = [d(("s1", 1), used=True), d(("s1", 1), used=False), d(("s2", 1), used=True, no_gain=True),
              d(("s3", 1), task=None, used=True), d(("s4", 1), judged=False, used=True)]
        m = s.summarize(ds)
        self.assertEqual((m["prompts"], m["deliveries"], m["judged"], m["net"], m["net_used"]), (4, 5, 4, 3, 2))
        self.assertEqual((m["tasks"], m["untasked"], m["top_task"], m["rest"]), (1, 1, 1, (1, 1)))
        self.assertFalse(s.passes(m), "3 net deliveries is under 100")

    def test_passes_needs_rate_volume_tasks_and_size(self):
        ds = [d(("s%d" % i, 1), task="r@t%d" % (i % 20), used=i % 10 < 7) for i in range(100)]
        self.assertTrue(s.passes(s.summarize(ds)))
        self.assertFalse(s.passes(s.summarize([dict(x, task="r@one") for x in ds])), "one task")
        self.assertFalse(s.passes(s.summarize([dict(x, block=1600) for x in ds])), "too big")
        self.assertFalse(s.passes(s.summarize([dict(x, used=i % 10 < 6) for i, x in enumerate(ds)])), "60% < 61.8%")

    def test_best_prefers_a_passing_arm_then_the_best_rate_with_volume(self):
        ok = dict(net=100, net_used=70, tasks=20, median=1000)
        small = dict(net=10, net_used=10, tasks=5, median=1000)
        low = dict(net=200, net_used=60, tasks=30, median=1000)
        self.assertEqual(s.best({"a": low, "b": ok, "c": small}), "b")
        self.assertEqual(s.best({"a": low, "c": small}), "a")


if __name__ == "__main__":
    unittest.main()
