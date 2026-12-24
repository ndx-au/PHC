"""Fail-fast browser monitoring must cancel outstanding UI work and preserve errors."""
import asyncio
import importlib.util
from pathlib import Path
import unittest

spec = importlib.util.spec_from_file_location('drupal_acceptance', Path(__file__).resolve().parents[1] / 'accept-drupal.py')
acceptance = importlib.util.module_from_spec(spec)
spec.loader.exec_module(acceptance)


class ServerErrorGuardTests(unittest.IsolatedAsyncioTestCase):
    async def test_server_error_interrupts_pending_ui_and_runs_cleanup(self):
        failed = asyncio.Event()
        started = asyncio.Event()
        cleaned = asyncio.Event()
        async def scenario():
            started.set()
            try:
                await asyncio.Event().wait()
            finally:
                cleaned.set()
        task = asyncio.create_task(acceptance.run_until_error(scenario(), failed))
        await started.wait()
        failed.set()
        with self.assertRaises(acceptance.common.CheckFailed):
            await asyncio.wait_for(task, 1)
        self.assertTrue(cleaned.is_set())

    async def test_normal_completion_and_assertion_failure_propagate(self):
        async def success():
            return 'complete'
        self.assertEqual(await acceptance.run_until_error(success(), asyncio.Event()), 'complete')
        async def failure():
            raise AssertionError('case failed')
        with self.assertRaisesRegex(AssertionError, 'case failed'):
            await acceptance.run_until_error(failure(), asyncio.Event())


if __name__ == '__main__':
    unittest.main()
