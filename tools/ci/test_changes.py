"""tools/ci/changes.sh: which jobs a change needs (python3 -m unittest discover -s tools/ci)."""
import pathlib
import subprocess
import tempfile
import unittest

SCRIPT = pathlib.Path(__file__).with_name("changes.sh")


class Changes(unittest.TestCase):
    def setUp(self):
        self.folder = tempfile.TemporaryDirectory()
        self.addCleanup(self.folder.cleanup)
        self.root = pathlib.Path(self.folder.name)
        self.git("init", "-q")
        self.base = self.commit(["README.md"])

    def git(self, *args):
        who = ["-c", "user.name=test", "-c", "user.email=test@example.com", "-c", "commit.gpgsign=false"]
        done = subprocess.run(["git", *who, *args], cwd=self.root, check=True, capture_output=True, text=True)
        return done.stdout.strip()

    def commit(self, names):
        for name in names:
            path = self.root / name
            path.parent.mkdir(parents=True, exist_ok=True)
            path.write_text(name)
        self.git("add", "-A")
        self.git("commit", "-q", "-m", "x")
        return self.git("rev-parse", "HEAD")

    def jobs(self, base, head):
        done = subprocess.run(["bash", SCRIPT, base, head], cwd=self.root, check=True, capture_output=True, text=True)
        return dict(line.split("=") for line in done.stdout.split())

    def test_a_change_runs_what_it_touches(self):
        docs = self.commit(["docs/a.md"])
        self.assertEqual(set(self.jobs(self.base, docs).values()), {"false"})
        player = self.commit(["crates/veylo-player/src/a.rs"])
        jobs = self.jobs(docs, player)
        self.assertEqual((jobs["player"], jobs["app"], jobs["package"], jobs["root"]), ("true", "true", "true", "false"))

    def test_a_long_list_hides_nothing(self):
        # The one that counts comes first, and more than a pipe holds after it.
        long = [f"docs/{'a-long-folder-name-' * 4}{i // 100}/{i:05}.md" for i in range(3000)]
        head = self.commit(["crates/veylo-player/src/a.rs", *long])
        for _ in range(5):
            self.assertEqual(self.jobs(self.base, head)["player"], "true")


if __name__ == "__main__":
    unittest.main()
