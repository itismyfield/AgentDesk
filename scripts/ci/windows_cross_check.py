import argparse
import os
from pathlib import Path
import shlex
import shutil
import subprocess
import sys


TARGET = "x86_64-pc-windows-gnu"
MINGW = "x86_64-w64-mingw32"
PACKAGES = ("g++-mingw-w64-x86-64-win32", "libclang-dev", "nasm")


def command():
    return ["cargo", "check", "--workspace", "--all-targets", "--target", TARGET]


def prepare_hosted_runner():
    installed = subprocess.run(
        ["dpkg-query", "-W", "-f=${Status}\\n", *PACKAGES],
        capture_output=True, text=True,
    )
    if installed.returncode or installed.stdout.splitlines() != ["install ok installed"] * len(PACKAGES):
        archives = Path(os.environ["RUNNER_TEMP"]) / "mingw-apt"
        archives.mkdir(exist_ok=True)
        install = ["sudo", "apt-get", "-o", f"Dir::Cache::archives={archives}",
                   "install", "-y", "--no-install-recommends", *PACKAGES]
        if subprocess.run(install).returncode:
            subprocess.run(["sudo", "apt-get", "update"], check=True)
            subprocess.run(install, check=True)


def cross_environment(env):
    env = dict(env)
    suffix = TARGET.replace("-", "_")
    compiler = f"{MINGW}-gcc"
    if not shutil.which(compiler, path=env.get("PATH")):
        raise OSError(f"{compiler} not found; install MinGW-w64 before running the Windows GNU check")
    env.setdefault(f"CC_{suffix}", compiler)
    env.setdefault(f"CXX_{suffix}", f"{MINGW}-g++")
    env.setdefault(f"CARGO_TARGET_{suffix.upper()}_LINKER", compiler)
    env.setdefault("CARGO_BUILD_JOBS", "2")
    bindgen = "BINDGEN_EXTRA_CLANG_ARGS"
    specific = f"{bindgen}_{suffix}"
    if not (env.get(specific) or env.get(f"{bindgen}_{TARGET}")):
        library = Path(subprocess.check_output(
            [compiler, "-print-file-name=libmingw32.a"], env=env, text=True,
        ).strip())
        include = library.parent.parent / "include"
        if not library.is_absolute() or not (include / "windows.h").is_file():
            raise OSError(f"MinGW-w64 headers not found; point {specific} to the target include directory")
        inherited = env.get(bindgen, "")
        env[specific] = f"{inherited} {shlex.join(['-I', str(include.resolve())])}".strip()
    return env


def main(argv=None):
    parser = argparse.ArgumentParser()
    parser.add_argument("--print-target", action="store_true")
    args = parser.parse_args(argv)
    if args.print_target:
        print(TARGET)
        return 0
    try:
        if sys.platform.startswith("linux") and os.environ.get("GITHUB_ACTIONS") == "true":
            if os.environ.get("RUNNER_ENVIRONMENT") == "github-hosted":
                prepare_hosted_runner()
            installed = subprocess.check_output(["rustup", "target", "list", "--installed"], text=True)
            if TARGET not in installed.splitlines() and subprocess.run(["rustup", "target", "add", TARGET]).returncode:
                raise OSError(f"Cannot install {TARGET}. Check network access and rustup write permissions.")
        return subprocess.run(command(), env=cross_environment(os.environ)).returncode
    except (OSError, subprocess.CalledProcessError) as error:
        print(f"Windows GNU cross check: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    sys.exit(main())
