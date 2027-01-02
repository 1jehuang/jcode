#!/usr/bin/env python3
from __future__ import annotations

import gzip
import importlib.util
import sys
import unittest
from argparse import Namespace
from pathlib import Path
from tempfile import TemporaryDirectory

MODULE_PATH = Path(__file__).with_name("analyze_runtime_memory_log.py")
SPEC = importlib.util.spec_from_file_location("runtime_memory_analyzer", MODULE_PATH)
assert SPEC and SPEC.loader
analyzer = importlib.util.module_from_spec(SPEC)
sys.modules[SPEC.name] = analyzer
SPEC.loader.exec_module(analyzer)

MB = 1024 * 1024


def sample(
    *,
    timestamp_ms: int,
    instance_id: str,
    pss_mb: int,
    allocated_mb: int,
    live_sessions: int | None = None,
    connected_clients: int = 0,
    total_json_mb: int = 0,
) -> analyzer.Sample:
    sessions = None
    kind = "process"
    if live_sessions is not None:
        kind = "attribution"
        sessions = {
            "live_count": live_sessions,
            "total_json_bytes": total_json_mb * MB,
            "total_payload_text_bytes": 0,
            "total_provider_cache_json_bytes": 0,
            "total_tool_result_bytes": 0,
            "total_large_blob_bytes": 0,
            "top_by_json_bytes": [],
        }
    raw = {
        "server": {"id": instance_id},
        "process": {
            "rss_bytes": pss_mb * MB,
            "os": {"pss_bytes": pss_mb * MB, "pss_anon_bytes": pss_mb * MB},
            "allocator": {
                "stats": {
                    "allocated_bytes": allocated_mb * MB,
                    "retained_bytes": 0,
                }
            },
        },
        "process_diagnostics": {"allocator_retained_resident_estimate_bytes": 0},
        "clients": {"connected_count": connected_clients},
        "sessions": sessions,
    }
    return analyzer.Sample(
        path=Path("server-runtime-memory-test.jsonl"),
        line_no=timestamp_ms,
        raw=raw,
        timestamp_ms=timestamp_ms,
        kind=kind,
        target="server",
        instance_id=instance_id,
        source=f"{kind}:test",
        trigger_category="test",
        trigger_reason="unit",
        sessions=sessions,
        totals=None,
    )


class RuntimeMemoryLogFileTests(unittest.TestCase):
    def setUp(self) -> None:
        directory = TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name).resolve()

    def test_days_selects_latest_dates_across_targets_and_formats(self) -> None:
        old = self.root / "server-runtime-memory-2026-05-01.jsonl"
        server = self.root / "server-runtime-memory-2026-05-02.gz.jsonl"
        client = self.root / "client-runtime-memory-2026-05-02.jsonl"
        latest = self.root / "client-runtime-memory-2026-05-03.gz.jsonl"
        old.write_text('{"timestamp_ms":1}\n')
        server.write_bytes(gzip.compress(b'{"timestamp_ms":2}\n'))
        client.write_text('{"timestamp_ms":3,"process":{"os":{"pss_bytes":10}}}\n')
        latest.write_bytes(gzip.compress(b'{"timestamp_ms":4,"process":{"os":{"pss_bytes":25}}}\n'))

        args = Namespace(paths=[], log_dir=str(self.root), days=1)
        self.assertEqual(analyzer.resolve_paths(args), [latest])
        args.days = 2
        paths = analyzer.resolve_paths(args)
        self.assertEqual(paths, sorted([server, client, latest]))
        samples = analyzer.load_samples(paths)
        self.assertEqual([s.target for s in samples], ["server", "client", "client"])
        summary = analyzer.summarize(samples, top_n=2, min_spike_bytes=1)
        self.assertEqual(summary["targets"]["server"]["sample_count"], 1)
        self.assertEqual(summary["targets"]["client"]["process"]["net_pss_growth_bytes"], 15)

    def test_days_ignores_malformed_and_invalid_dates(self) -> None:
        valid = self.root / "client-runtime-memory-2024-02-29.gz.jsonl"
        valid.touch()
        for suffix in ("foo", "2025-02-29.gz", "2026-1-01", "2026-W01-1"):
            (self.root / f"server-runtime-memory-{suffix}.jsonl").touch()

        args = Namespace(paths=[str(self.root)], log_dir=None, days=1)
        self.assertEqual(analyzer.resolve_paths(args), [valid])

    def test_explicit_archive_preserves_samples_and_line_numbers(self) -> None:
        archive = self.root / "server-runtime-memory-2026-05-02.gz.jsonl"
        archive.write_bytes(gzip.compress(b'\nnot-json\n{"timestamp_ms":3,"server":{"id":"old"}}'))
        args = Namespace(paths=[str(archive)], log_dir=None, days=1)

        self.assertEqual(analyzer.extract_log_date(archive), "2026-05-02")
        paths = analyzer.resolve_paths(args)
        self.assertEqual(paths, [archive])
        (loaded,) = analyzer.load_samples(paths)
        self.assertEqual((loaded.path, loaded.line_no, loaded.instance_id), (archive, 3, "old"))

    def test_interrupted_publication_prefers_original_only_for_its_own_path(self) -> None:
        original = self.root / "server-runtime-memory-2026-05-02.jsonl"
        archive = original.with_suffix(".gz.jsonl")
        original.write_text('{"timestamp_ms":1}\n{"timestamp_ms":2}\n')
        archive.write_bytes(gzip.compress(b'{"timestamp_ms":1}\n'))
        other = self.root / "other" / archive.name
        other.parent.mkdir()
        other.write_bytes(gzip.compress(b'{"timestamp_ms":3}\n'))

        for inputs in ([self.root], [archive, original], [original, archive]):
            with self.subTest(inputs=inputs):
                args = Namespace(paths=[str(p) for p in [*inputs, other]], log_dir=None, days=None)
                paths = analyzer.resolve_paths(args)
                self.assertEqual(paths, sorted([original, other]))
                self.assertEqual([s.timestamp_ms for s in analyzer.load_samples(paths)], [1, 2, 3])


class RuntimeMemoryAnalyzerTests(unittest.TestCase):
    def test_load_samples_skips_json_lines_that_are_not_objects(self) -> None:
        import tempfile

        payload = "\n".join(
            [
                "[1]",
                "3",
                "null",
                "\"text\"",
                '{"timestamp_ms": 5, "server": {"id": "server"}, "process": {}}',
            ]
        )
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "server-runtime-memory-test.jsonl"
            path.write_text(payload)
            samples = analyzer.load_samples([path])
        self.assertEqual(len(samples), 1)
        self.assertEqual(samples[0].timestamp_ms, 5)

    def test_latest_instance_filter_prevents_cross_reload_spikes(self) -> None:
        samples = [
            sample(timestamp_ms=1, instance_id="old", pss_mb=1800, allocated_mb=1700),
            sample(timestamp_ms=2, instance_id="old", pss_mb=1900, allocated_mb=1800),
            sample(timestamp_ms=3, instance_id="new", pss_mb=80, allocated_mb=40),
            sample(timestamp_ms=4, instance_id="new", pss_mb=120, allocated_mb=70),
        ]

        selected = analyzer.select_latest_instances(samples)

        self.assertEqual({item.instance_id for item in selected}, {"new"})
        summary = analyzer.process_summary(selected)
        self.assertEqual(summary["baseline_pss_bytes"], 80 * MB)
        self.assertEqual(summary["net_pss_growth_bytes"], 40 * MB)

    def test_explicit_instance_selection_preserves_historical_incident(self) -> None:
        samples = [
            sample(timestamp_ms=1, instance_id="old", pss_mb=70, allocated_mb=38, live_sessions=9),
            sample(
                timestamp_ms=2,
                instance_id="old",
                pss_mb=3900,
                allocated_mb=3700,
                live_sessions=1140,
                connected_clients=5,
            ),
            sample(timestamp_ms=3, instance_id="new", pss_mb=80, allocated_mb=40, live_sessions=2),
        ]

        selected = analyzer.select_instance(samples, "old")
        summary = analyzer.summarize_target(selected, top_n=5, min_spike_bytes=8 * MB)
        inventory = analyzer.instance_inventory(samples)

        self.assertEqual({item.instance_id for item in selected}, {"old"})
        self.assertEqual(summary["session_population"]["peak_live_sessions"], 1140)
        self.assertEqual(summary["incident"]["primary_cause"], "runaway_live_session_population")
        self.assertEqual([item["instance_id"] for item in inventory], ["new", "old"])

    def test_runaway_session_population_is_primary_cause(self) -> None:
        samples = [
            sample(
                timestamp_ms=1,
                instance_id="server",
                pss_mb=70,
                allocated_mb=38,
                live_sessions=9,
                connected_clients=0,
                total_json_mb=1,
            ),
            sample(
                timestamp_ms=2,
                instance_id="server",
                pss_mb=3900,
                allocated_mb=3700,
                live_sessions=1140,
                connected_clients=5,
                total_json_mb=360,
            ),
        ]

        summary = analyzer.summarize_target(samples, top_n=5, min_spike_bytes=8 * MB)
        incident = summary["incident"]
        population = summary["session_population"]

        self.assertEqual(incident["severity"], "critical")
        self.assertEqual(incident["primary_cause"], "runaway_live_session_population")
        self.assertEqual(incident["confidence"], "high")
        self.assertEqual(population["net_live_session_growth"], 1131)
        self.assertGreater(population["allocator_growth_per_added_session_bytes"], 2 * MB)
        self.assertIn("Pause or cap", incident["recommended_actions"][0]["action"])

    def test_allocator_retention_has_purge_first_action(self) -> None:
        current = sample(
            timestamp_ms=1,
            instance_id="server",
            pss_mb=1500,
            allocated_mb=500,
            live_sessions=8,
            connected_clients=5,
            total_json_mb=100,
        )
        current.raw["process_diagnostics"]["allocator_retained_resident_estimate_bytes"] = 600 * MB
        coverage = analyzer.build_coverage_report(current)
        incident = analyzer.build_incident_assessment(
            [current], analyzer.process_summary([current]), coverage, analyzer.session_population_summary([current])
        )

        self.assertEqual(incident["primary_cause"], "allocator_retention")
        self.assertIn("purge", incident["recommended_actions"][0]["action"].lower())


if __name__ == "__main__":
    unittest.main()
