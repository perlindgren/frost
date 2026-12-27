"""Checks the release plan and that dependency inspection rejects external runtimes."""
import unittest
from build import (check_archive, check_windows_binaries, check_windows_imports,
                   release_plan, windows_imports)


def package(name, nice=None, member=True):
    """A slice of `cargo metadata` output, shaped like the real thing."""
    info = {'name': name, 'id': f'{name}#1.0.0',
            'metadata': {'nice': nice} if nice is not None else {}}
    return info, member


def metadata(*packages):
    return {'workspace_members': [p['id'] for p, member in packages if member],
            'packages': [p for p, member in packages]}


class ReleasePlan(unittest.TestCase):
    def test_shipping_members_are_the_ones_that_say_so(self):
        plan = release_plan(metadata(
            package('nice-wah', {'ship': True, 'binaries': 3}),
            package('nice-azo', {'ship': False, 'binaries': 2}),
            package('nice-common', None),
            package('azo', {'ship': True, 'binaries': 99}, member=False),
        ))
        self.assertEqual({'nice-wah': 3}, plan)

    def test_a_shipping_member_that_cannot_count_itself_is_refused(self):
        for nice in ({'ship': True}, {'ship': True, 'binaries': 0},
                     {'ship': True, 'binaries': 'three'}, {'ship': True, 'binaries': True}):
            with self.subTest(nice=nice), self.assertRaises(RuntimeError) as failure:
                release_plan(metadata(package('nice-wah', nice)))
            self.assertIn('nice-wah', str(failure.exception))

    def test_a_workspace_that_ships_nothing_is_refused(self):
        # An edited manifest that lost every block would otherwise build an empty
        # download and call it a release.
        with self.assertRaises(RuntimeError):
            release_plan(metadata(package('nice-common', None)))


class ArchiveContents(unittest.TestCase):
    PATHS = ['plugins/Nice Wah.clap', 'plugins/Nice Wah.vst3',
             'standalone/nice-wah-standalone.exe', 'standalone/nice-rack-standalone.exe']
    PLAN = {'nice-wah': 3, 'nice-rack': 1}

    def test_a_matching_archive_passes(self):
        check_archive(self.PLAN, self.PATHS)

    def test_a_short_archive_is_refused(self):
        with self.assertRaises(RuntimeError) as failure:
            check_archive(self.PLAN, self.PATHS[:2])
        self.assertIn('Expected 4 native binaries from 2 shipping members, inspected 2',
                      str(failure.exception))

    def test_a_member_that_shipped_nothing_is_named_even_when_the_count_is_right(self):
        # nice-wah's three files plus a stranger's executable: four files, and the
        # rack is simply gone. Only the per-name check can see that.
        with self.assertRaises(RuntimeError) as failure:
            check_archive(self.PLAN, ['plugins/Nice Wah.clap', 'plugins/Nice Wah.vst3',
                                      'standalone/nice-wah-standalone.exe',
                                      'standalone/nice-eq-standalone.exe'])
        self.assertIn('nice-rack', str(failure.exception))


class WindowsDependencies(unittest.TestCase):
    def test_parse_dumpbin(self):
        self.assertEqual(windows_imports('    KERNEL32.dll\n    USER32.dll\nSummary\n'),
                         {'KERNEL32.dll', 'USER32.dll'})

    def test_system_imports(self):
        check_windows_imports({'KERNEL32.dll', 'bcryptprimitives.dll',
                               'BCRYPTPRIMITIVES.DLL', 'combase.dll', 'ComBase.dll', 'api-ms-win-core-synch-l1-2-0.dll'})

    def test_dynamic_runtime_rejected(self):
        for dll in ('VCRUNTIME140.dll', 'MSVCP140.dll', 'ucrtbase.dll',
                    'api-ms-win-crt-runtime-l1-1-0.dll'):
            with self.subTest(dll=dll), self.assertRaises(RuntimeError):
                check_windows_imports({dll})

    def test_all_rejected_dependencies_and_binaries_are_reported(self):
        with self.assertRaises(RuntimeError) as failure:
            check_windows_binaries([
                ('plugin.clap', {'unknown.dll', 'VCRUNTIME140.dll'}),
                ('standalone.exe', {'another.dll'}),
            ])
        for expected in ('plugin.clap', 'standalone.exe', 'unknown.dll',
                         'VCRUNTIME140.dll', 'another.dll'):
            self.assertIn(expected, str(failure.exception))

    def test_external_runtime_rejected(self):
        with self.assertRaises(RuntimeError):
            check_windows_imports({'libgcc_s_seh-1.dll'})


if __name__ == '__main__':
    unittest.main()
