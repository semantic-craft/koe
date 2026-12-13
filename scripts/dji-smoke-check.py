#!/usr/bin/env python3
import importlib.util
from pathlib import Path
import sys


def main(argv=None):
    target = Path(__file__).resolve().with_name('koe-accept.py')
    spec = importlib.util.spec_from_file_location('koe_accept', target)
    if spec is None or spec.loader is None:
        raise RuntimeError(f'无法加载 {target}')
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module.main(argv)


if __name__ == '__main__':
    raise SystemExit(main(sys.argv[1:]))
