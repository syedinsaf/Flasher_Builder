"""Portable staging parity, sparse sizes and native process/worker checks."""
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import tempfile
import threading
import time
import unittest
from unittest.mock import patch
from flasher_builder.backend import ROOT, BuildError, Cancelled, Catalog, Worker, package
from flasher_builder.selftest import verify_super
import zipfile
from flasher_builder.host import tool, worker_command
from flasher_builder.native_pipeline import stage, image_size, pack_super


class NativePipelineTests(unittest.TestCase):
    def test_pinned_tools_and_native_extractor_version(self):
        for entry in json.loads((ROOT/'tools/dependencies.json').read_text()):
            path = ROOT/entry['path']
            if path.is_file(): self.assertEqual(hashlib.sha256(path.read_bytes()).hexdigest(), entry['sha256'])
        result = subprocess.run([str(tool(ROOT, 'otaripper')), '--version'], capture_output=True, text=True)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertIn('3.5.0', result.stdout)

    def test_frozen_worker_is_native_on_both_systems(self):
        for platform, name in [('win32', 'FlasherBuilderWorker.exe'), ('linux', 'FlasherBuilderWorker')]:
            with patch('flasher_builder.host.sys.platform', platform), patch('flasher_builder.host.sys.frozen', True, create=True):
                command = worker_command(ROOT)
            self.assertEqual(command, [str(ROOT / name)])
            self.assertNotIn('wsl.exe', command)

    def test_all_supported_selections_stage_same_images_as_actions(self):
        workflow = Catalog()
        original = json.loads((ROOT / 'bloat/assets-manifest.json').read_text())
        raw = b'Native staging image\0' * 256
        sha = hashlib.sha256(raw).hexdigest()
        manifest = dict(schema_version=1, repository='owner/private', tag='fixture',
            files={p: sha for p in original['files']}, assets={sha: dict(asset_id=1,
                asset_name='fixture.img', bytes=len(raw), sha256=sha, raw_bytes=len(raw), raw_sha256=sha, encoding='identity')})
        with tempfile.TemporaryDirectory(prefix='native-stage-') as tmp:
            root = Path(tmp); assets = root / 'assets'; assets.mkdir()
            for name in ('flasher_scripts', 'scripts', 'build_scripts', 'build_tools_assets', 'lpmake', 'otaripper'):
                shutil.copytree(ROOT / name, assets / name, ignore=shutil.ignore_patterns('__pycache__'))
            (assets / 'Platform-Tools').mkdir(); (assets / 'bloat').mkdir()
            (assets / 'bloat/assets-manifest.json').write_text(json.dumps(manifest))
            source = root / 'local'
            for relative in manifest['files']:
                path = source / Path(relative).relative_to('bloat'); path.parent.mkdir(parents=True, exist_ok=True); path.write_bytes(raw)
            for index, ((kind, dev, region), builder) in enumerate(workflow.builders.items()):
                with self.subTest(device=dev, kind=kind, region=region):
                    output = stage(Worker(), assets, root / 'native', dev, kind, region, source)
                    images = {p.relative_to(output).as_posix(): p.read_bytes() for p in output.rglob('*.img')}
                    self.assertTrue(images)
                    self.assertTrue(all(data == raw for data in images.values()))
                    if os.name == 'posix':
                        env = os.environ | dict(DEV=dev, FTYPE=kind, REGION=region, BUILDER_SH=builder,
                            OUT_DIR=str(root/'actions'), GITHUB_WORKSPACE=str(assets), GITHUB_ENV=str(root/'env'),
                            BLOAT_SOURCE_DIR=str(source), BLOAT_REQUIRE_LOCAL='1', BLOAT_CACHE_DIR=str(root/'cache'))
                        result = subprocess.run(['bash', str(assets/'scripts/stage_files.sh')], env=env, capture_output=True, text=True)
                        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                        legacy = root / 'actions' / output.name
                        expected = {p.relative_to(legacy).as_posix(): p.read_bytes() for p in legacy.rglob('*.img')}
                        if dev == 'Ace6T' and region in ('IN', 'GLO'):
                            self.assertNotIn('Super/odm.img', images)
                            expected.pop('Super/odm.img')  # Desktop streams a patch-matched ODM at build time.
                        self.assertEqual(images, expected)
                        shutil.rmtree(root/'actions')
                    shutil.rmtree(root/'native')

    def test_lpmake_handles_large_partitions_and_offsets(self):
        with tempfile.TemporaryDirectory(prefix='native-large-sparse-') as tmp:
            directory = Path(tmp)
            blocks = 5 * 1024**3 // 4096
            header = struct.pack('<IHHHHIIII', 0xed26ff3a, 1, 0, 28, 12, 4096, blocks, 1, 0)
            sparse = directory/'expanded-size.img'
            sparse.write_bytes(header + struct.pack('<HHII', 0xcac3, 0, blocks, 12))
            self.assertEqual(image_size(sparse), 5*1024**3)
            for name in ('vendor', 'product'): (directory/(name+'.img')).write_bytes(b'V'*4096)
            small_sparse = struct.pack('<IHHHHIIII', 0xed26ff3a, 1, 0, 28, 12, 4096, 4, 1, 0)
            (directory/'system.img').write_bytes(small_sparse + struct.pack('<HHII', 0xcac1, 0, 4, 12+16384) + b'S'*16384)
            pack_super(Worker(), ROOT, directory, 16*1024**3)
            self.assertEqual(image_size(directory/'super.img'), 16*1024**3)
            # Allocate a 5 GiB system partition with a small initial image. This
            # exercises true offsets above 4 GiB without scanning gigabytes of
            # fixture zeros through the Windows compatibility runtime.
            command = [tool(ROOT, 'lpmake'), '--metadata-size', '65536', '--metadata-slots', '3',
                '--virtual-ab', '--device', 'super:17179869184', '--group', 'qti_dynamic_partitions_a:17175674880',
                '--partition', 'system_a:readonly:5368709120:qti_dynamic_partitions_a', '--image', 'system_a=system.img',
                '--partition', 'vendor_a:readonly:4096:qti_dynamic_partitions_a', '--image', 'vendor_a=vendor.img',
                '--sparse', '--output', 'large-offset.img']
            Worker().run(command, cwd=directory, env=os.environ | {'TMPDIR': '.'})
            image = (directory/'large-offset.img').read_bytes()
            locations = verify_super(image, dict(system=b'S'*16384, vendor=b'V'*4096))
            self.assertGreater(locations['vendor_a'][0], 4*1024**3)
            self.assertLess(len(image), 4*1024**2)

    def test_output_zip_keeps_unix_executable_modes_on_every_host(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); source = root/'files'; source.mkdir()
            for name, data in [('run.sh', b'#!/bin/sh'), ('update-binary', b'recovery'), ('fastboot', b'\x7fELFpayload'), ('boot.img', b'boot')]:
                path = source/name; path.write_bytes(data); path.chmod(0o644)
            archive = root/'package.zip'; package(Worker(), source, archive)
            with zipfile.ZipFile(archive) as z:
                for name in ('run.sh', 'update-binary', 'fastboot'):
                    self.assertEqual((z.getinfo(name).external_attr >> 16) & 0o777, 0o755)
                self.assertEqual((z.getinfo('boot.img').external_attr >> 16) & 0o777, 0o644)

    def test_fastzip_multichunk_compatibility_sha256_and_python_fallback(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); source = root/'files'; source.mkdir()
            (source/'empty.txt').write_bytes(b'')
            (source/'run.sh').write_bytes(b'#!/bin/sh\necho ok\n')
            large_data = ((b'SPARSE_BLOCK_0123456789ABCDEF\n' * 68)[:2048]) * 2560 # ~5 MiB > 2 MiB chunk
            (source/'super.img').write_bytes(large_data)
            archive = root/'package.zip'; package(Worker(), source, archive)
            with zipfile.ZipFile(archive) as z:
                self.assertIsNone(z.testzip())
                self.assertEqual(z.read('empty.txt'), b'')
                self.assertEqual(z.read('super.img'), large_data)
                info = z.getinfo('super.img')
                self.assertEqual(info.flag_bits & 0x0008, 0) # No DATA_DESCRIPTOR_FLAG for linear streamers
            with archive.open('rb') as f:
                self.assertEqual(f.read(4), b'PK\x03\x04')
                f.seek(6); flags = struct.unpack('<H', f.read(2))[0]
                self.assertEqual(flags & 0x0008, 0)
            sha_line = archive.with_suffix('.zip.sha256').read_text(encoding='utf-8').strip()
            self.assertEqual(sha_line, f'{hashlib.sha256(archive.read_bytes()).hexdigest()}  {archive.name}')

            fallback = root/'fallback.zip'
            with patch('flasher_builder.backend.tool', return_value=root/'missing-fastzip'):
                package(Worker(), source, fallback)
            with zipfile.ZipFile(fallback) as z:
                self.assertIsNone(z.testzip())
                self.assertEqual(z.read('super.img'), large_data)

    def test_fastzip_cancellation_removes_partial_file(self):
        fastzip = tool(ROOT, 'fastzip')
        if not fastzip.is_file():
            self.skipTest('fastzip binary not built for host')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp); source = root/'files'; source.mkdir()
            (source/'super.img').write_bytes(os.urandom(8 * 1024 * 1024))
            cancel = root/'cancel'; cancel.touch()
            archive = root/'cancelled.zip'
            with self.assertRaises(Cancelled):
                package(Worker(cancel), source, archive)
            self.assertFalse(archive.exists())
            self.assertFalse(archive.with_suffix('.zip.part').exists())

    @unittest.skipUnless(os.name == 'nt', 'Windows process cancellation')
    def test_windows_cancellation_stops_native_child(self):
        with tempfile.TemporaryDirectory() as tmp:
            cancel = Path(tmp)/'cancel'
            timer = threading.Timer(.4, cancel.touch); timer.start()
            start = time.monotonic()
            try:
                with self.assertRaises(Cancelled):
                    Worker(cancel).run([sys.executable, '-c', 'import time; time.sleep(30)'])
                self.assertLess(time.monotonic()-start, 5)
            finally: timer.join()


if __name__ == '__main__': unittest.main()
