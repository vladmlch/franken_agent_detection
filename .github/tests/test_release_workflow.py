"""Offline regression tests for the actual release workflow shell snippets.

Requires Python, PyYAML, bash and jq. Cargo and curl are replaced with local
test executables: this test never publishes or contacts a registry.
"""
import json
import os
from pathlib import Path
import subprocess
import tempfile
import unittest

import yaml

WORKFLOW = yaml.safe_load((Path(__file__).parents[1] / 'workflows/release.yml').read_text())


def step(job, name):
    return next(s for s in WORKFLOW['jobs'][job]['steps'] if s.get('name') == name)


class ReleaseWorkflow(unittest.TestCase):
    def run_script(self, script, **env):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            for name, body in {
                'cargo': 'exit "${FAKE_CARGO_EXIT:-1}"',
                'curl': 'printf "%s" "$FAKE_RESPONSE"; exit "${FAKE_CURL_EXIT:-0}"',
            }.items():
                executable = root / name
                executable.write_text('#!/bin/bash\n' + body + '\n')
                executable.chmod(0o700)
            output = root / 'outputs'
            command_env = dict(os.environ, PATH=f'{root}:{os.environ["PATH"]}',
                               GITHUB_OUTPUT=str(output), CARGO_REGISTRY_TOKEN='test-only',
                               VERSION='0.3.12')
            command_env.update(env)
            result = subprocess.run(['bash', '-e', '-o', 'pipefail', '-c', script],
                                    cwd=root, env=command_env, capture_output=True, text=True)
            return result, output.read_text() if output.exists() else ''

    def test_manual_tag_is_resolved_without_using_branch_contents(self):
        result, output = self.run_script(step('verify', 'Resolve version from tag')['run'],
                                         GITHUB_REF='refs/heads/main', REQUESTED_TAG='v0.3.12')
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('version=0.3.12\n', output)
        self.assertIn('tag=v0.3.12\n', output)
        self.assertEqual(step('verify', 'Checkout')['with']['ref'], 'refs/tags/${{ steps.version.outputs.tag }}')
        self.assertEqual(step('publish-crates', 'Checkout')['with']['ref'], 'refs/tags/${{ needs.verify.outputs.tag }}')
        self.assertEqual(step('github-release', 'Create GitHub release')['with']['tag_name'], '${{ needs.verify.outputs.tag }}')

    def test_invalid_manual_tag_is_rejected(self):
        result, _ = self.run_script(step('verify', 'Resolve version from tag')['run'],
                                    GITHUB_REF='refs/heads/main', REQUESTED_TAG='v0.3.12$(exit 0)')
        self.assertNotEqual(result.returncode, 0)

    def test_exact_published_version_is_idempotent(self):
        result, _ = self.run_script(step('publish-crates', 'Publish')['run'],
                                    FAKE_RESPONSE=json.dumps({'version': {'num': '0.3.12', 'yanked': False}}))
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_other_published_version_does_not_hide_publish_failure(self):
        result, _ = self.run_script(step('publish-crates', 'Publish')['run'],
                                    FAKE_RESPONSE=json.dumps({'version': {'num': '0.3.11', 'yanked': False}}))
        self.assertNotEqual(result.returncode, 0)

    def test_yanked_or_unreachable_version_does_not_hide_failure(self):
        for response, code in [({'version': {'num': '0.3.12', 'yanked': True}}, '0'), ({}, '22')]:
            with self.subTest(response=response, code=code):
                result, _ = self.run_script(step('publish-crates', 'Publish')['run'],
                                            FAKE_RESPONSE=json.dumps(response), FAKE_CURL_EXIT=code)
                self.assertNotEqual(result.returncode, 0)

    def test_successful_publish_does_not_need_registry_lookup(self):
        result, _ = self.run_script(step('publish-crates', 'Publish')['run'],
                                    FAKE_CARGO_EXIT='0', FAKE_CURL_EXIT='22', FAKE_RESPONSE='')
        self.assertEqual(result.returncode, 0, result.stderr)

    def test_missing_registry_token_is_a_failure(self):
        result, _ = self.run_script(step('publish-crates', 'Publish')['run'],
                                    CARGO_REGISTRY_TOKEN='', FAKE_CARGO_EXIT='0', FAKE_RESPONSE='')
        self.assertNotEqual(result.returncode, 0)


if __name__ == '__main__':
    unittest.main()
