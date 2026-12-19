"""Stage local packages only. Never submit a manifest or update a tap."""

import argparse
import json
from pathlib import Path
import sys
import tempfile

sys.path.insert(0, str(Path(__file__).resolve().parent))
import release

HOME = 'https://github.com/' + release.REPO


def url(tag, target):
    return f'{HOME}/releases/download/{tag}/{release.ASSETS[target]}'


def formula(tag, hashes):
    arm, intel = release.MACS
    return f'''class Sawyer < Formula
  desc "Coding agent for the terminal"
  homepage "{HOME}"
  version "{tag[1:]}"
  license "AGPL-3.0-only"

  on_macos do
    on_arm do
      url "{url(tag, arm)}"
      sha256 "{hashes[release.ASSETS[arm]]}"
    end
    on_intel do
      url "{url(tag, intel)}"
      sha256 "{hashes[release.ASSETS[intel]]}"
    end
  end

  depends_on :macos

  def install
    bin.install "sawyer"
  end

  test do
    assert_equal "sawyer #{{version}}", shell_output("#{{bin}}/sawyer --version").strip
  end
end
'''


def winget(tag, hashes, publisher):
    target = release.WINDOWS
    return f'''# yaml-language-server: $schema=https://aka.ms/winget-manifest.singleton.1.9.0.schema.json
PackageIdentifier: JavierMuniz.Sawyer
PackageVersion: "{tag[1:]}"
PackageLocale: en-US
Publisher: {json.dumps(publisher)}
PackageName: Sawyer
PackageUrl: {HOME}
License: AGPL-3.0-only
LicenseUrl: {HOME}/blob/{tag}/LICENSE
ShortDescription: Coding agent for the terminal
Installers:
  - Architecture: x64
    InstallerType: zip
    NestedInstallerType: portable
    NestedInstallerFiles:
      - RelativeFilePath: sawyer.exe
        PortableCommandAlias: sawyer
    InstallerUrl: {url(tag, target)}
    InstallerSha256: {hashes[release.ASSETS[target]].upper()}
ManifestType: singleton
ManifestVersion: 1.9.0
'''


def stage(channel, version, output, pin=None):
    release.stable(version)
    with tempfile.TemporaryDirectory() as directory:
        tmp = Path(directory)
        tag, hashes = release.metadata(tmp, version)
        if channel == 'homebrew':
            for target in release.MACS:
                binary = release.unpack(tmp, tag, hashes, target)
                release.check_binary(binary, tag, target, None)
            name, content = 'sawyer.rb', formula(tag, hashes)
        else:
            target = release.WINDOWS
            binary = release.unpack(tmp, tag, hashes, target)
            publisher = release.check_binary(binary, tag, target, pin)
            name, content = 'JavierMuniz.Sawyer.yaml', winget(tag, hashes, publisher)
    output.mkdir()
    with (output / name).open('x', encoding='utf-8', newline='\n') as out:
        out.write(content)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('channel', choices=('homebrew', 'winget'))
    parser.add_argument('tag')
    parser.add_argument('output', type=Path)
    parser.add_argument('--publisher-sha256')
    args = parser.parse_args()
    stage(args.channel, args.tag, args.output, args.publisher_sha256)
