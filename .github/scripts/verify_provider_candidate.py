#!/usr/bin/env python3
"""Independent staging-only verifier. Supply approved run and artifact pins, not a tag.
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
from urllib.parse import urlsplit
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


class Hold(ValueError):
    """A fixed, safe-to-display rejection reason."""


def require(test, message):
    if not test:
        raise Hold(message)


def fields(obj, **expected):
    for key, value in expected.items():
        actual = obj.get(key) if isinstance(obj, dict) else None
        require(type(actual) is type(value) and actual == value, f'mismatch: {key}')


def gh(args, limit=2 * 1024 * 1024):
    # Bound stdout even if the peer returns more bytes than it advertised.
    with subprocess.Popen(['gh', *args], stdout=subprocess.PIPE, stderr=subprocess.DEVNULL,
                          env={**os.environ, 'GH_HOST': 'github.com', 'GH_PROMPT_DISABLED': '1'}) as p:
        try:
            data = p.stdout.read(limit + 1)
            require(len(data) <= limit, 'oversize gh result')
            if p.wait() != 0:
                raise Hold('GitHub verification or lookup failed: ' + args[0])
            return data
        finally:
            if p.poll() is None:
                p.kill()


def api(endpoint, limit=2 * 1024 * 1024):
    return gh(['api', '--hostname', 'github.com', f'repos/{REPO}/{endpoint}'], limit)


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


def check_annotations(check, annotations, sha, run_id, job_id):
    fields(check, id=job_id, name=ATTESTER, head_sha=sha, status='completed', conclusion='success',
           details_url=f'{URL}/actions/runs/{run_id}/job/{job_id}')
    fields(check['app'], id=15368, slug='github-actions')
    count = check['output']['annotations_count']
    require(type(count) is int and isinstance(annotations, list) and len(annotations) == count,
            'incomplete attester annotations')
    for note in annotations:
        message = note['message']
        require(isinstance(message, str) and not re.search(r'[\x00-\x08\x0b-\x0c\x0e-\x1f\x7f-\x9f]', message),
                'invalid annotation message')
        require('digest validation failed' not in message and 'Could not find the following artifact IDs' not in message,
                'artifact download warning')


def check_run_artifact(listing, art_id, outer):
    fields(listing, total_count=1)
    artifacts = listing['artifacts']
    require(isinstance(artifacts, list) and len(artifacts) == 1, 'expected one exact run artifact')
    fields(artifacts[0], id=art_id, name='chatgpt-provider-android', expired=False, digest='sha256:' + outer)


def check_artifact(artifact, run_id, sha, art_id, outer):
    fields(artifact, id=art_id, name='chatgpt-provider-android', expired=False, digest='sha256:' + outer)
    fields(artifact['workflow_run'], id=run_id, head_sha=sha, head_branch='main',
           repository_id=REPO_ID, head_repository_id=REPO_ID)
    expires = artifact['expires_at']
    require(isinstance(expires, str) and re.fullmatch(r'[0-9]{4}-[0-9]{2}-[0-9]{2}T[0-9]{2}:[0-9]{2}:[0-9]{2}Z', expires),
            'invalid artifact expiry')
    try:
        expired = datetime.fromisoformat(expires.replace('Z', '+00:00')) <= datetime.now(timezone.utc)
    except ValueError:
        raise Hold('invalid artifact expiry') from None
    require(not expired, 'expired artifact')
    n = artifact['size_in_bytes']
    require(type(n) is int and 0 < n <= LIMIT + 1024 * 1024, 'invalid ZIP size')
    return n


def digest(data):
    return hashlib.sha256(data).hexdigest()


def verified_tar(raw, size, outer):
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
        tar = archive.read(TAR)
        inner = digest(tar)
        require(archive.read(SIDECAR) == f'{inner}  {TAR}\n'.encode(), 'sidecar content or inner tar digest')
    return tar, inner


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


def check_attestation_record(listing, results, attestation_id):
    # gh's verified JSON omits the REST record ID. Match the full verified bundle to
    # the exact authenticated digest record. Parse its locator as data only: never
    # follow the storage URL or log its query string.
    verified_bundle = results[0]['attestation']['bundle']
    path = rf'/attestations/{REPO_ID}/[0-9]{{4}}/[0-9]{{2}}/[0-9]{{2}}/{attestation_id}\.json\.sn'
    matches = []
    for record in listing['attestations']:
        if type(record.get('repository_id')) is not int or record['repository_id'] != REPO_ID:
            continue
        location = record['bundle_url']
        if not isinstance(location, str) or re.search(r'[^!-~]', location):
            continue
        try:
            url = urlsplit(location)
        except ValueError:
            continue
        if url.scheme == 'https' and url.netloc == 'tmaproduction.blob.core.windows.net' and re.fullmatch(path, url.path):
            matches.append(record)
    require(len(matches) == 1 and matches[0]['bundle'] == verified_bundle,
            'exact attestation record does not match verified bundle')


def verify(sha, run_id, art_id, outer, attestation_id):
    require(re.fullmatch('[0-9a-f]{40}', sha) and re.fullmatch('[0-9a-f]{64}', outer)
            and all(type(n) is int and 0 < n <= 9007199254740991 for n in (run_id, art_id, attestation_id)),
            'invalid pins')
    run = json.loads(api(f'actions/runs/{run_id}'))
    jobs = json.loads(api(f'actions/runs/{run_id}/attempts/1/jobs?per_page=100'))
    job_id = check_run(run, jobs, sha, run_id)
    check = json.loads(api(f'check-runs/{job_id}'))
    annotations = json.loads(api(f'check-runs/{job_id}/annotations?per_page=100'))
    check_annotations(check, annotations, sha, run_id, job_id)
    listing = json.loads(api(f'actions/runs/{run_id}/artifacts?per_page=100'))
    check_run_artifact(listing, art_id, outer)
    art = json.loads(api(f'actions/artifacts/{art_id}'))
    size = check_artifact(art, run_id, sha, art_id, outer)
    tar, inner = verified_tar(api(f'actions/artifacts/{art_id}/zip', size), size, outer)
    with tempfile.TemporaryDirectory(prefix='provider-candidate-') as tmp:
        path = Path(tmp, TAR)
        path.write_bytes(tar)
        results = gh(['attestation', 'verify', str(path), '--repo', REPO, '--signer-workflow',
                      f'{REPO}/{WORKFLOW}', '--signer-digest', sha, '--source-digest', sha,
                      '--source-ref', REF, '--cert-oidc-issuer', ISSUER, '--deny-self-hosted-runners',
                      '--predicate-type', PREDICATE, '--format', 'json'])
    results = json.loads(results)
    invocation = check_verified(results, sha, run_id, inner)
    records = json.loads(api(f'attestations/sha256:{inner}'))
    check_attestation_record(records, results, attestation_id)
    return dict(repository=REPO, workflow=WORKFLOW, source=sha, invocation=invocation,
                artifact_id=art_id, attestation_id=attestation_id, zip_sha256=outer, tar_sha256=inner)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--reviewed-sha', required=True)
    parser.add_argument('--run-id', type=int, required=True)
    parser.add_argument('--artifact-id', type=int, required=True, help='approved exact same-run artifact ID')
    parser.add_argument('--zip-sha256', required=True, help='independently recorded upload/ZIP SHA-256')
    parser.add_argument('--attestation-id', type=int, required=True, help='approved exact GitHub attestation ID')
    args = parser.parse_args()
    try:
        print(json.dumps(verify(args.reviewed_sha, args.run_id, args.artifact_id, args.zip_sha256,
                                args.attestation_id), sort_keys=True))
    except (ValueError, OSError, KeyError, TypeError, IndexError, AttributeError, zipfile.BadZipFile, RuntimeError) as exc:
        # Do not render even a malformed REST value, ZIP name, or peer error.
        raise SystemExit('HOLD: ' + (str(exc) if isinstance(exc, Hold) else 'invalid readback'))
