import sys
import unittest
from pathlib import Path

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from run_official_matrix import inspect_serial, matrix_failed, select_groups


class OfficialMatrixTests(unittest.TestCase):
    start = b"#### OS COMP TEST GROUP START basic-musl ####\r\n"
    end = b"#### OS COMP TEST GROUP END basic-musl ####\r\n"
    result = b"[oscomp] result basic-musl exit=0\r\n"
    shutdown = b"[kernel] Idle process exit with exit_code 0 ...\r\n"

    def inspect(self, serial, rc=0, timeout=False):
        return inspect_serial(serial, "basic-musl", rc, timeout)

    def test_select_groups_without_repeating_boots(self):
        self.assertEqual(len(select_groups([])), 24)
        self.assertEqual(select_groups(["basic-musl", "basic"]), ["basic-musl", "basic-glibc"])
        with self.assertRaises(ValueError):
            select_groups(["basic-typo"])

    def test_extract_only_the_selected_group(self):
        serial = b"boot\n" + self.start + b"case\0\r\n" + self.end + self.result + self.shutdown
        result, body = self.inspect(serial)
        self.assertEqual(result["status"], "complete")
        self.assertEqual(body, "case\n")

    def test_timeout_preserves_partial_output(self):
        result, body = self.inspect(self.start + b"case\r\n", None, True)
        self.assertEqual(result["status"], "timeout")
        self.assertEqual(result["coverage"], "partial")
        self.assertEqual(body, "case\n")

    def test_panic_takes_precedence_over_qemu_error(self):
        result, body = self.inspect(self.start + b"case\n[kernel] PANIC pid=3\n", 1)
        self.assertEqual(result["status"], "panic")
        self.assertEqual(body, "case\n")
        self.assertEqual(result["diagnostics"], ["[kernel] PANIC pid=3"])

    def test_repeated_group_markers_do_not_feed_the_judge(self):
        result, body = self.inspect(self.start * 2 + self.end + self.result + self.shutdown)
        self.assertEqual(result["status"], "incomplete")
        self.assertEqual(body, "")

    def test_failed_shell_is_distinct_from_incomplete_group(self):
        result, body = self.inspect(b"[oscomp] result basic-musl exit=-11\n" + self.shutdown)
        self.assertEqual(result["status"], "launcher_error")
        self.assertEqual(result["script_exit"], -11)
        self.assertEqual(body, "")

    def test_strict_matrix_limits_basic_to_full_scores(self):
        row = {"group": "basic-glibc", "status": "complete",
               "judge": {"status": "scored", "score": 102, "maximum": 102}}
        self.assertFalse(matrix_failed([row], strict=True))
        self.assertTrue(matrix_failed([{**row, "judge": {"status": "unavailable"}}], strict=True))
        row["judge"]["score"] = 99
        self.assertTrue(matrix_failed([row], strict=True))
        self.assertFalse(matrix_failed([row], strict=False))

    def test_strict_matrix_rejects_failed_or_incomplete_groups(self):
        for status in ("script_error", "timeout", "panic", "qemu_error", "incomplete"):
            with self.subTest(status=status):
                row = {"group": "ltp-musl", "status": status, "judge": {"status": "unavailable"}}
                self.assertTrue(matrix_failed([row], strict=True))
                self.assertFalse(matrix_failed([row], strict=False))

    def test_strict_iperf_requires_six_unique_successes(self):
        names = ["BASIC_UDP", "BASIC_TCP", "PARALLEL_UDP", "PARALLEL_TCP", "REVERSE_UDP", "REVERSE_TCP"]
        lines = [f"====== iperf {case} end: success ======\r\n".encode() for case in names]
        def failed(results):
            serial = self.start + b"".join(results) + self.end + self.result + self.shutdown
            row, _ = inspect_serial(serial.replace(b"basic-", b"iperf-"), "iperf-musl", 0, False)
            self.assertEqual(row["status"], "complete")
            row.update(group="iperf-musl", judge={"status": "unavailable"})
            return matrix_failed([row], strict=True)

        self.assertFalse(failed(lines))
        self.assertTrue(failed(lines[:-1]))
        self.assertTrue(failed(lines + lines[:1]))
        self.assertTrue(failed(lines[:-1] + lines[:1]))
        self.assertTrue(failed(lines[:-1] + [lines[-1].replace(b"success", b"fail")]))
        self.assertTrue(failed(lines[:-1] + [lines[-1].replace(b"iperf", b"netperf")]))

    def test_matrix_allows_complete_group_without_a_public_judge(self):
        row = {"group": "ltp-musl", "status": "complete", "judge": {"status": "unavailable"}}
        self.assertFalse(matrix_failed([row], strict=True))


if __name__ == "__main__":
    unittest.main()
