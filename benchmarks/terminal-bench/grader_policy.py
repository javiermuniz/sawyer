"""Allow chroot only in the reviewed, isolated image graders. Never change worker flags."""
import json

from worker import docker


# These digests cover the staged instruction, task.toml, environment/Dockerfile and original tests.
JAILS = {
    'alexgshaw/path-tracing': (
        'd76f760d84ce5278f07577523cc3848b11eb1ab00e858e182b67c55a21131a01',
        'sha256:4b44725102cd627dfa895191a5a30d16dae3c5623bb43da6459f79135db6b482'),
    'alexgshaw/path-tracing-reverse': (
        'cb0fd855134e6850cbbc4bf817677eaa916e0fe5facd97c91c089b717f89a921',
        'sha256:7911e42479d8f6d8af1248bc52442a0efbc5a33e3ecf535fdc20d252a2c64142'),
}


def grader_flags(pin, digest, base, grader):
    flags = ['--pull=never', '--network=none', '--cap-drop=ALL', '--security-opt=no-new-privileges',
             '--pids-limit=128', '--user=0:0', '--workdir=/']
    repo, _, image = pin.partition('@')
    if repo not in JAILS:
        return flags
    if (digest, image) != JAILS[repo]:
        raise ValueError('Unreviewed chroot task or image')
    layers = base['RootFS']['Layers']
    if not layers or grader['RootFS']['Layers'][:len(layers)] != layers:
        raise ValueError('The chroot grader must derive from its pinned task image')
    security = json.loads(docker('info', '--format', '{{json .SecurityOptions}}').stdout)
    if 'name=rootless' not in security:
        raise RuntimeError('The chroot grader requires rootless Docker')
    flags.append('--cap-add=SYS_CHROOT')
    # Exercise the real syscall before the worker can spend tokens. No task files are mounted.
    docker('run', '--rm', *flags, '--memory=128m', '--cpus=1', '--entrypoint=/usr/sbin/chroot',
           grader['Id'], '/', '/bin/true')
    return flags
