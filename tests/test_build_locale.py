import os
import sys
import unittest
from pathlib import Path

sys.path.insert(
    0, str(Path(__file__).resolve().parents[1] / "src")
)

import build_env


class BuildLocaleTests(unittest.TestCase):

    def resolve(self, base):
        return build_env.environment(
            base, "", "x86_64"
        )

    def test_ascii_locale_replaced(self):
        env = self.resolve({
            "LC_ALL": "C",
            "LANG": "C"
        })

        self.assertEqual(env["LC_ALL"], "C.UTF-8")
        self.assertEqual(env["LANG"], "C.UTF-8")
        self.assertEqual(env["LANGUAGE"], "C")

    def test_missing_locale(self):
        env = self.resolve({})
        self.assertEqual(env["LC_ALL"], "C.UTF-8")

    def test_localized_environment(self):
        env = self.resolve({
            "LANG": "ru_RU.UTF-8",
            "LANGUAGE": "ru"
        })

        self.assertEqual(env["LANGUAGE"], "C")
        self.assertEqual(env["LC_ALL"], "C.UTF-8")

    def test_original_environment_unchanged(self):
        original = {"LC_ALL": "C"}

        self.resolve(original)

        self.assertEqual(original, {"LC_ALL": "C"})

    def test_resource_and_auth_settings_preserved(self):
        base = {
            "MAKEFLAGS": "-j3",
            "CARGO_BUILD_JOBS": "3",
            "SUDO_ASKPASS": "/usr/bin/false",
            "SUDOFLAGS": "-n",
            "HOME": "/example"
        }

        env = self.resolve(base)

        for key, value in base.items():
            self.assertEqual(env[key], value)


if __name__ == "__main__":
    unittest.main(verbosity=2)
