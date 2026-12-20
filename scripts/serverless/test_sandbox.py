#!/usr/bin/env python3
"""Run the app-core gateway acceptance test with the matching local guest image.

Supply the trusted execution directory from the backend checkout, an already
built local image and the native jcode-app-core --lib test executable. No
broker, AWS, model, real account, or integration-test credential is needed.
"""
import argparse
from contextlib import ExitStack
from importlib.machinery import SourceFileLoader
from importlib.util import module_from_spec, spec_from_loader
import os
from pathlib import Path
import subprocess
import tempfile
import time
import uuid


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--guest', type=Path, required=True)
    parser.add_argument('--image', required=True)
    parser.add_argument('--binary', type=Path, required=True)
    parser.add_argument('--production-idle', action='store_true')
    args = parser.parse_args()
    loader = SourceFileLoader('smoke', str(args.guest / 'tests/smoke.py'))
    smoke = module_from_spec(spec_from_loader('smoke', loader))
    loader.exec_module(smoke)
    docker = smoke.docker
    image = docker('image', 'inspect', '--format', '{{.Id}}', args.image)
    with ExitStack() as stack:
        root = Path(stack.enter_context(tempfile.TemporaryDirectory(dir=os.getenv('JCODE_SCRATCH_DIR'))))
        key = root / 'device'
        subprocess.run(['ssh-keygen', '-q', '-f', key, '-t', 'ed25519', '-C', '', '-N', ''], check=True)
        network = docker('network', 'create', '--internal', 'sandbox-test-' + uuid.uuid4().hex)
        stack.callback(docker, 'network', 'rm', network)
        volume = docker('volume', 'create')
        stack.callback(docker, 'volume', 'rm', volume)
        with smoke.guest(root, image, network, volume, key) as (cid, _, _, pin):
            ip = docker('inspect', '--format', '{{range .NetworkSettings.Networks}}{{.IPAddress}}{{end}}', cid)
            env = dict(PATH=os.defpath, HOME=str(root), TMPDIR=str(root), JCODE_TEST_SESSION='1',
                       JCODE_HOME=str(root / '.jcode'), JCODE_NO_TELEMETRY='1',
                       JCODE_TEST_GUEST_KEY=str(key), JCODE_TEST_GUEST_PIN=pin, JCODE_TEST_GUEST_IP=ip)
            test = 'serverless_runtime::sandbox::tests::pinned_execution_guest_end_to_end'
            result = subprocess.run([args.binary.resolve(), '--ignored', '--exact', test], check=True,
                                    timeout=60, text=True, env=env, stdout=subprocess.PIPE)
            print(result.stdout, flush=True)
            if '1 passed' not in result.stdout:
                raise RuntimeError('The selected binary did not run the guest test')
            if args.production_idle:
                start = time.monotonic()
                if docker('wait', cid, timeout=205) != '0' or not 175 <= time.monotonic() - start <= 200:
                    raise RuntimeError('Guest did not shut down on its normal idle deadline')
                print('Verified guest shutdown after gateway idle disconnect', flush=True)


if __name__ == '__main__':
    main()
