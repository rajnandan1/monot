import unittest

import secret_scan as s

TOKEN = "ghp_" + "Zq8Xw3Kp9Lm2Nv7Bc4Rt6Yh1Jd5Fg0Sa3Ew8"  # made up, split so that no scanner flags this file
PASSWORD = "Fake*Pass" + "!word42"


class Gitleaks(unittest.TestCase):
    """The cases of src/scan.rs, so the port and Monot's own scan stay the same."""

    def test_every_rule_that_needs_no_file_path_loads(self):
        sc = s.Scanner()
        self.assertEqual(len(sc.rules), 217)
        self.assertTrue(any(r["id"] == "generic-api-key" and r["entropy"] == 3.5 and len(r["allow"]) == 4 for r in sc.rules))

    def test_redacts_keys_not_hashes(self):
        sc = s.Scanner()
        out, ids = sc.redact("set GH token %s then commit 9fceb02d0ae598e95dc970b74767f19372d61af8" % TOKEN)
        self.assertEqual(out, "set GH token [REDACTED:github-pat] then commit 9fceb02d0ae598e95dc970b74767f19372d61af8")
        self.assertEqual(ids, ["github-pat"])
        clean = "session 3e80859b-c1a7-496e-b442-4bc915c22b07 at abc1234def, see src/api/key_store.rs"
        self.assertEqual(sc.redact(clean), (clean, []))

    def test_go_patterns(self):
        self.assertEqual(s.go_to_python(r"^\$(?:\d+|{\d+})$"), r"^\$(?:[0-9]+|\{[0-9]+})$")
        self.assertEqual(s.go_to_python(r"[\w.-]{0,50}[[:alnum:]]\b"), r"[0-9A-Za-z_.-]{0,50}[0-9A-Za-z]\b")
        self.assertEqual(s.go_to_python(r"\b(ab-(?i)[a-z]{2})(?:x|$)"), r"\b(ab-(?i:[a-z]{2}))(?:x|$)")
        self.assertEqual(s.go_to_python(r"k(?i)ey"), r"k(?i:ey)")


class Extra(unittest.TestCase):
    def test_a_password_gitleaks_misses_loses_only_its_value(self):
        sc = s.Scanner()
        for text, want in [
            ("DB_PASSWORD='%s' DB_USER=app" % PASSWORD, "DB_PASSWORD='[REDACTED:eval-env-secret]' DB_USER=app"),
            ('TRACKING_PASSWORD=\'\\"%s\\"\'' % PASSWORD, 'TRACKING_PASSWORD=\'\\"[REDACTED:eval-env-secret]\\"\''),
            ("postgres://app:%s@db:5432/shop" % PASSWORD, "postgres://app:[REDACTED:eval-url-password]@db:5432/shop"),
        ]:
            self.assertEqual(sc.redact(text)[0], want)

    def test_scrub_keeps_keys_and_plain_values(self):
        row = dict(id="c0123456789", address="github.com/acme/shop/cache-flag", at=5, signals=[dict(call="KEY_TOKEN=" + TOKEN)])
        got = s.Scanner().scrub(row)
        self.assertEqual({k: got[k] for k in ("id", "address", "at")}, {k: row[k] for k in ("id", "address", "at")})
        self.assertNotIn(TOKEN, str(got))


if __name__ == "__main__":
    unittest.main()
