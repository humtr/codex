#!/usr/bin/env python3
"""Independent staging-only verifier. Supply the approved commit and run, not a tag.
Uses authenticated gh API and gh attestation verify; never installs or publishes.
"""
import argparse
from datetime import datetime, timezone
import hashlib
import io
import json
import os
from pathlib import Path
import re
import stat
import subprocess
import tempfile
import zipfile

REPO = 'humtr/codex'
REPO_ID = 1259896022
WORKFLOW = '.github/workflows/chatgpt-provider.yml'
WORKFLOW_ID = 426924550
REF = 'refs/heads/main'
URL = 'https://github.com/' + REPO
BUILDER = f'{URL}/{WORKFLOW}@{REF}'
ATTESTER = 'Attest non-release Provider candidate'
TAR = 'chatgpt-provider-aarch64-linux-android.tar.gz'
SIDECAR = TAR + '.sha256'
LIMIT = 64 * 1024 * 1024
PREDICATE = 'https://slsa.dev/provenance/v1'
ISSUER = 'https://token.actions.githubusercontent.com'


def require(test, message):
    if not test:
        raise ValueError(message)


def fields(obj, **expected):
    for key, value in expected.items():
        require(type(obj[key]) is type(value) and obj[key] == value, f'mismatch: {key}')


def gh(args, limit=2 * 1024 * 1024):
    # Bound stdout even if the peer returns more bytes than it advertised.
    with subprocess.Popen(['gh', *args], stdout=subprocess.PIPE,
                          env={**os.environ, 'GH_HOST': 'github.com', 'GH_PROMPT_DISABLED': '1'}) as p:
        try:
            data = p.stdout.read(limit + 1)
            require(len(data) <= limit, 'oversize gh result')
            if p.wait() != 0:
                raise ValueError('GitHub verification or lookup failed: ' + args[0])
            return data
        finally:
            if p.poll() is None:
                p.kill()


def api(endpoint, limit=2 * 1024 * 1024):
    return gh(['api', '--hostname', 'github.com', f'repos/{REPO}/actions/{endpoint}'], limit)


def check_run(run, jobs, sha, run_id):
    fields(run, id=run_id, run_attempt=1, workflow_id=WORKFLOW_ID, path=WORKFLOW,
           head_sha=sha, head_branch='main', event='workflow_dispatch',
           status='completed', conclusion='success')
    for key in ['repository', 'head_repository']:
        fields(run[key], id=REPO_ID, full_name=REPO)
    require(len(jobs['jobs']) == jobs['total_count'], 'incomplete job list')
    byname = {j['name']: j for j in jobs['jobs']}
    names = {'Format, clippy, Rust tests, and AppHost Python tests': 'success',
             'Cross-compile and package aarch64-linux-android chatgpt-provider': 'success',
             ATTESTER: 'success', 'Publish signed chatgpt-provider GitHub Release': 'skipped'}
    require(len(jobs['jobs']) == len(names) and set(byname) == set(names), 'unexpected jobs')
    for name, conclusion in names.items():
        fields(byname[name], run_id=run_id, head_sha=sha, status='completed', conclusion=conclusion)
    job_id = byname[ATTESTER]['id']
    require(type(job_id) is int and job_id > 0, 'invalid attester job ID')
    return job_id


def receipt(log, run_id):
    # Only the exact output marker, never the shell command displayed by Actions.
    require(b"digest validation failed" not in log and b"Could not find the following artifact IDs" not in log,
            'artifact download warning')
    matches = re.findall(rb'(?m)^[0-9T:.+Z-]+ PROVIDER-CANDIDATE/v1 run=([1-9][0-9]*) artifact=([1-9][0-9]{0,15}) zip=([a-f0-9]{64}) tar=([a-f0-9]{64})\r?$', log)
    require(len(matches) == 1 and int(matches[0][0]) == run_id, 'missing/ambiguous output receipt')
    _, art_id, outer, inner = matches[0]
    return int(art_id), outer.decode(), inner.decode()


def check_artifact(artifact, run_id, sha, art_id, outer):
    fields(artifact, id=art_id, name='chatgpt-provider-android', expired=False, digest='sha256:' + outer)
    fields(artifact['workflow_run'], id=run_id, head_sha=sha, head_branch='main',
           repository_id=REPO_ID, head_repository_id=REPO_ID)
    require(datetime.fromisoformat(artifact['expires_at'].replace('Z', '+00:00')) > datetime.now(timezone.utc),
            'expired artifact')
    n = artifact['size_in_bytes']
    require(type(n) is int and 0 < n <= LIMIT + 1024 * 1024, 'invalid ZIP size')
    return n


def digest(data):
    return hashlib.sha256(data).hexdigest()


def verified_tar(raw, size, outer, inner):
    require(size == len(raw) and digest(raw) == outer, 'outer ZIP size/digest')
    with zipfile.ZipFile(io.BytesIO(raw)) as archive:
        entries = archive.infolist()
        require(sorted(z.filename for z in entries) == sorted([TAR, SIDECAR]), 'ZIP inventory')
        for z in entries:
            # DOS archive attribute 0x10 is a directory. POSIX creators may omit file type.
            mode = z.external_attr >> 16
            require(z.orig_filename == z.filename and not z.is_dir() and not z.external_attr & 0x10
                    and stat.S_IFMT(mode) in (0, stat.S_IFREG) and not z.flag_bits & 1, 'ZIP type')
            require(0 < z.file_size <= (LIMIT if z.filename == TAR else 256), 'ZIP member size')
        require(archive.read(SIDECAR) == f'{inner}  {TAR}\n'.encode(), 'sidecar content')
        tar = archive.read(TAR)
    require(digest(tar) == inner, 'inner tar digest')
    return tar


def check_verified(results, sha, run_id, inner):
    # Caller obtains these *only* from successful official gh verification of that tar.
    require(isinstance(results, list) and len(results) == 1, 'expected one verified result')
    result = results[0]['verificationResult']
    invocation = f'{URL}/actions/runs/{run_id}/attempts/1'
    cert = result['signature']['certificate']
    fields(cert, issuer=ISSUER, buildSignerURI=BUILDER, buildSignerDigest=sha,
           sourceRepositoryURI=URL, sourceRepositoryIdentifier=str(REPO_ID),
           sourceRepositoryRef=REF, sourceRepositoryDigest=sha, runnerEnvironment='github-hosted')
    if 'runInvocationURI' in cert:
        fields(cert, runInvocationURI=invocation)
    statement = result['statement']
    fields(statement, **{'_type': 'https://in-toto.io/Statement/v1'}, predicateType=PREDICATE,
           subject=[{'name': TAR, 'digest': {'sha256': inner}}])
    definition = statement['predicate']['buildDefinition']
    fields(definition, buildType='https://actions.github.io/buildtypes/workflow/v1',
           resolvedDependencies=[{'uri': f'git+{URL}@{REF}', 'digest': {'gitCommit': sha}}])
    fields(definition['externalParameters']['workflow'], repository=URL, path=WORKFLOW, ref=REF)
    fields(definition['internalParameters']['github'], repository_id=str(REPO_ID),
           event_name='workflow_dispatch', runner_environment='github-hosted')
    details = statement['predicate']['runDetails']
    fields(details['builder'], id=BUILDER)
    fields(details['metadata'], invocationId=invocation)
    return invocation


def verify(sha, run_id):
    require(re.fullmatch('[0-9a-f]{40}', sha) and type(run_id) is int and run_id > 0, 'invalid pins')
    run = json.loads(api(f'runs/{run_id}'))
    jobs = json.loads(api(f'runs/{run_id}/attempts/1/jobs?per_page=100'))
    job_id = check_run(run, jobs, sha, run_id)
    art_id, outer, inner = receipt(api(f'jobs/{job_id}/logs', 4 * 1024 * 1024), run_id)
    art = json.loads(api(f'artifacts/{art_id}'))
    size = check_artifact(art, run_id, sha, art_id, outer)
    tar = verified_tar(api(f'artifacts/{art_id}/zip', size), size, outer, inner)
    with tempfile.TemporaryDirectory(prefix='provider-candidate-') as tmp:
        path = Path(tmp, TAR)
        path.write_bytes(tar)
        results = gh(['attestation', 'verify', str(path), '--repo', REPO, '--signer-workflow',
                      f'{REPO}/{WORKFLOW}', '--signer-digest', sha, '--source-digest', sha,
                      '--source-ref', REF, '--cert-oidc-issuer', ISSUER, '--deny-self-hosted-runners',
                      '--predicate-type', PREDICATE, '--format', 'json'])
    invocation = check_verified(json.loads(results), sha, run_id, inner)
    return dict(repository=REPO, workflow=WORKFLOW, source=sha, invocation=invocation,
                artifact_id=art_id, zip_sha256=outer, tar_sha256=inner)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reviewed-sha', required=True)
    parser.add_argument('--run-id', type=int, required=True)
    args = parser.parse_args()
    try:
        print(json.dumps(verify(args.reviewed_sha, args.run_id), sort_keys=True))
    except (KeyError, ValueError, OSError, TypeError, IndexError, zipfile.BadZipFile) as exc:
        raise SystemExit(f'HOLD: {exc}')
