import importlib.util
import pathlib
import struct
import tempfile
import unittest
from unittest.mock import patch


class ArchitectureTests(unittest.TestCase):
    def load(self, arch):
        path = pathlib.Path(__file__).resolve().parents[1] / 'package-release.py'
        spec = importlib.util.spec_from_file_location('package_release', path)
        module = importlib.util.module_from_spec(spec)
        with patch('platform.machine', return_value=arch):
            spec.loader.exec_module(module)
        return module

    def test_architectures_accept_matching_elf_and_reject_other(self):
        for arch, machine, loader in [('x86_64', 62, '/lib64/ld-linux-x86-64.so.2'),
                                      ('aarch64', 183, '/lib/ld-linux-aarch64.so.1')]:
            with self.subTest(arch=arch), tempfile.TemporaryDirectory() as tmp:
                module = self.load(arch)
                binary = pathlib.Path(tmp).resolve() / 'gottem'
                header = bytearray(20)
                header[:6] = b'\x7fELF\x02\x01'
                struct.pack_into('<HH', header, 16, 3, machine)
                binary.write_bytes(header)
                def fake_command(*args):
                    if '--version-info' in args:
                        return 'GLIBC_2.36'
                    if '--program-headers' in args:
                        return f'Requesting program interpreter: {loader}'
                    return '(NEEDED) Shared library: [libc.so.6]'
                with patch.object(module, 'command', side_effect=fake_command):
                    self.assertEqual(module.inspect_binary(binary)['architecture'], arch)
                    struct.pack_into('<H', header, 18, 183 if machine == 62 else 62)
                    binary.write_bytes(header)
                    with self.assertRaises(ValueError):
                        module.inspect_binary(binary)


if __name__ == '__main__':
    unittest.main()
