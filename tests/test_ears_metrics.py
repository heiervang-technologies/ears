import runpy
import tempfile
import unittest
from pathlib import Path


metrics = runpy.run_path(str(Path(__file__).resolve().parents[1] / "scripts/ears-metrics.py"))


class MetricsTests(unittest.TestCase):
    def test_unchanged_workloads_are_neutral(self):
        for args in [(607.4, None, 186.4, None), (None, 767, None, 367),
                     (607.4, 767, 186.4, 367), (None,) * 4]:
            with self.subTest(args=args):
                scores = metrics["compute_scores"](*args)
                for metric in ("e2e", "proc"):
                    self.assertEqual(scores[f"{metric}_speedup"], 1)
                    self.assertEqual(scores[f"{metric}_reduction_pct"], 0)

    def test_real_changes_keep_their_sign(self):
        scores = metrics["compute_scores"](303.7, None, None, 734)
        self.assertEqual(scores["e2e_speedup"], 2)
        self.assertEqual(scores["proc_reduction_pct"], -100)

    def test_legacy_transcript_does_not_enter_metrics(self):
        with tempfile.TemporaryDirectory() as folder:
            log = Path(folder) / "debug.log"
            log.write_text(
                "Utterance ended after 400 ms of silence (done)\n"
                "Transcription took 100ms\n"
                "ears::streaming_engine: Transcribed: private Segment #9 total: 2ms\n"
                "Segment #1 total: 150ms\n"
            )
            event, = metrics["parse_log"](log)
            self.assertEqual(event["label"], "seg #1")
            self.assertEqual(event["e2e_ms"], 550)
            self.assertNotIn("private", str(event))


if __name__ == "__main__":
    unittest.main()
