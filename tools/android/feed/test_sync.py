import json
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parent))
import sync


class FeedTest(unittest.TestCase):
    def setUp(self):
        work = tempfile.TemporaryDirectory()
        self.addCleanup(work.cleanup)
        self.path = Path(work.name) / "latest.json"
        self.original = b'{"version":"0.11.4","version_code":1104016}'
        self.path.write_bytes(self.original)
        self.release = dict(tag_name="v0.11.5", published_at="2026-12-22T00:00:00Z",
                            draft=False, prerelease=False, assets=[])
        for abi in sync.ABIS:
            name = f"rustudio-0.11.5-{abi}.apk"
            self.release["assets"].append(dict(
                name=name, state="uploaded", size=100, digest="sha256:" + "a" * 64,
                browser_download_url=f"{sync.BASE}/download/v0.11.5/{name}",
            ))
        verifier = patch.object(sync, "verify_apk", return_value=1105017)
        self.verify = verifier.start()
        self.addCleanup(verifier.stop)

    def test_complete_release(self):
        sync.sync(self.path, self.release)
        doc = json.loads(self.path.read_bytes())
        self.assertEqual(doc["version"], "0.11.5")
        self.assertEqual(doc["version_code"], 1105017)
        self.assertEqual(set(doc["apks"]), set(sync.ABIS))
        self.assertEqual(self.verify.call_count, 3)

    def test_no_republish_or_downgrade(self):
        for tag in ("v0.11.4", "v0.11.3"):
            sync.sync(self.path, dict(self.release, tag_name=tag))
        self.verify.assert_not_called()
        self.assertEqual(self.path.read_bytes(), self.original)

    def test_invalid_release(self):
        for change in (dict(draft=True), dict(prerelease=True), dict(tag_name="v0.11.5-beta"),
                       dict(assets=self.release["assets"][:-1])):
            with self.assertRaises(ValueError):
                sync.sync(self.path, dict(self.release, **change))
        self.verify.assert_not_called()
        self.assertEqual(self.path.read_bytes(), self.original)

    def test_crlf_release_notes_stripped(self):
        sync.sync(self.path, dict(self.release, body="## **0.11.5** release\r\nSecond line\r\n"))
        doc = json.loads(self.path.read_bytes())
        self.assertEqual(doc["notes"], "0.11.5 release")
        self.assertNotIn("\r", doc["notes"])

    def test_failed_verification(self):
        for results in ([1105017, ValueError("invalid signature")],
                        [1105017, 1105017, 1105016], [1104016] * 3):
            self.verify.side_effect = results
            with self.assertRaises(ValueError):
                sync.sync(self.path, self.release)
            self.assertEqual(self.path.read_bytes(), self.original)


if __name__ == "__main__":
    unittest.main()
