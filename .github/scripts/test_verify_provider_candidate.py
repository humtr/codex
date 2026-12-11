"""Use synthetic API/gh replies, but exercise the verifier entry point and actual workflow shells."""
import copy
import io
import json
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch
import zipfile

import verify_provider_candidate as v

SHA = '1' * 40
R, A, J, AT = 373, 459, 602, 597
SUBJECT = b'synthetic bytes, not a release'
INNER = v.digest(SUBJECT)
INV = f'{v.URL}/actions/runs/{R}/attempts/1'
WF = (Path(__file__).resolve().parents[1] / 'workflows/chatgpt-provider.yml').read_text()


def zip_bytes(contents=None):
    buf = io.BytesIO()
    with zipfile.ZipFile(buf, 'w') as z:
        entries = contents if contents is not None else [(v.TAR, SUBJECT), (v.SIDECAR, f'{INNER}  {v.TAR}\n')]
        for name, data in entries:
            z.writestr(name, data)
    return buf.getvalue()


class Readback(unittest.TestCase):
    def setUp(self):
        repo = dict(id=v.REPO_ID, full_name=v.REPO)
        self.run = dict(id=R, run_attempt=1, workflow_id=v.WORKFLOW_ID, path=v.WORKFLOW, head_sha=SHA,
                        head_branch='main', event='workflow_dispatch', status='completed', conclusion='success',
                        repository=repo.copy(), head_repository=repo.copy())
        self.jobs = dict(total_count=4, jobs=[
            dict(id=J+i, name=name, run_id=R, head_sha=SHA, status='completed', conclusion=c)
            for i, (name, c) in enumerate([
                (v.ATTESTER, 'success'), ('Format, clippy, Rust tests, and AppHost Python tests', 'success'),
                ('Cross-compile and package aarch64-linux-android chatgpt-provider', 'success'),
                ('Publish signed chatgpt-provider GitHub Release', 'skipped')])])
        self.raw = zip_bytes()
        self.outer = v.digest(self.raw)
        self.check = dict(id=J, head_sha=SHA, status='completed', conclusion='success', name=v.ATTESTER,
                          details_url=f'{v.URL}/actions/runs/{R}/job/{J}', app=dict(id=15368,slug='github-actions'),
                          output=dict(annotations_count=1))
        self.notes = [dict(message='Unrelated runner warning; never rendered')]
        self.art = dict(id=A, name='chatgpt-provider-android', expired=False,
                        expires_at='2999-01-01T00:00:00Z', digest='sha256:'+self.outer, size_in_bytes=len(self.raw),
                        workflow_run=dict(id=R, head_sha=SHA, head_branch='main', repository_id=v.REPO_ID,
                                          head_repository_id=v.REPO_ID))
        self.listing = dict(total_count=1, artifacts=[self.art.copy()])
        self.bundle = {'mediaType': 'test', 'dsseEnvelope': {'payload':'synthetic'}}
        self.record = dict(repository_id=v.REPO_ID, bundle=copy.deepcopy(self.bundle),
                           bundle_url=f'https://tmaproduction.blob.core.windows.net/attestations/{v.REPO_ID}/2026/12/11/{AT}.json.sn?not-real')
        self.records = dict(attestations=[self.record])
        self.cert = dict(issuer=v.ISSUER, buildSignerURI=v.BUILDER, buildSignerDigest=SHA, sourceRepositoryURI=v.URL,
                         sourceRepositoryIdentifier=str(v.REPO_ID), sourceRepositoryRef=v.REF,
                         sourceRepositoryDigest=SHA, runnerEnvironment='github-hosted', runInvocationURI=INV)
        self.statement = {'_type': 'https://in-toto.io/Statement/v1', 'predicateType': v.PREDICATE,
                          'subject': [dict(name=v.TAR, digest=dict(sha256=INNER))],
                          'predicate': dict(buildDefinition=dict(buildType='https://actions.github.io/buildtypes/workflow/v1',
                              resolvedDependencies=[dict(uri=f'git+{v.URL}@{v.REF}', digest=dict(gitCommit=SHA))],
                              externalParameters=dict(workflow=dict(path=v.WORKFLOW, repository=v.URL, ref=v.REF)),
                              internalParameters=dict(github=dict(repository_id=str(v.REPO_ID),
                                  event_name='workflow_dispatch', runner_environment='github-hosted'))),
                              runDetails=dict(builder=dict(id=v.BUILDER), metadata=dict(invocationId=INV)))}
        self.results = [dict(attestation=dict(bundle=self.bundle), verificationResult=dict(signature=dict(certificate=self.cert), statement=self.statement))]
        self.denied = None

    def fake_api(self, route, limit=2*1024*1024):
        if route == self.denied:
            raise ValueError('HTTP 404')
        self.assertNotIn('/logs', route)
        if route == f'actions/artifacts/{A}/zip':
            return self.raw
        return json.dumps({f'actions/runs/{R}': self.run, f'actions/runs/{R}/attempts/1/jobs?per_page=100': self.jobs,
                           f'check-runs/{J}': self.check, f'check-runs/{J}/annotations?per_page=100': self.notes,
                           f'actions/runs/{R}/artifacts?per_page=100': self.listing,
                           f'actions/artifacts/{A}': self.art, f'attestations/sha256:{INNER}': self.records}[route]).encode()

    def fake_gh(self, args, limit=None):
        self.assertEqual(args[:2], ['attestation', 'verify'])
        self.assertEqual(Path(args[2]).read_bytes(), SUBJECT)
        self.assertEqual(args[3:], ['--repo', v.REPO, '--signer-workflow', f'{v.REPO}/{v.WORKFLOW}',
            '--signer-digest', SHA, '--source-digest', SHA, '--source-ref', v.REF,
            '--cert-oidc-issuer', v.ISSUER, '--deny-self-hosted-runners', '--predicate-type', v.PREDICATE,
            '--format', 'json'])
        if self.denied == 'attestation':
            raise ValueError('HTTP 404 or unavailable')
        return json.dumps(self.results)

    def run_readback(self):
        with patch.object(v, 'api', self.fake_api), patch.object(v, 'gh', self.fake_gh):
            return v.verify(SHA, R, A, self.outer, AT)

    def test_fixture_verified_path_not_crypto(self):
        result = self.run_readback()
        self.assertEqual(result['invocation'], INV)
        self.assertEqual(result['attestation_id'], AT)
        self.assertEqual(result['tar_sha256'], INNER)
        self.assertNotIn('not-real', json.dumps(result))

    def test_tampered_zip_members(self):
        for entries in [[(v.TAR, SUBJECT+b'x'), (v.SIDECAR, f'{INNER}  {v.TAR}\n')],
                        [(v.TAR, SUBJECT), (v.SIDECAR, 'not a checksum')], [(v.TAR, SUBJECT)],
                        [(v.TAR, SUBJECT), ('../elsewhere', b'no')]]:
            raw = zip_bytes(entries)
            with self.subTest(entries=[n for n, _ in entries]), self.assertRaises(ValueError):
                v.verified_tar(raw, len(raw), v.digest(raw))
        sym = zipfile.ZipInfo(v.TAR)
        sym.external_attr = 0o120777 << 16
        raw = zip_bytes([(sym, SUBJECT), (v.SIDECAR, 'sidecar')])
        with self.assertRaisesRegex(ValueError, 'ZIP type'):
            v.verified_tar(raw, len(raw), v.digest(raw))


def negative(label, edit):
    def test(self):
        edit(self)
        with self.assertRaises((ValueError, KeyError)):
            self.run_readback()
    setattr(Readback, 'test_reject_' + label, test)


for name, target, key, new in [
    ('wrong_repo', 'run', 'repository', dict(id=5, full_name=v.REPO)),
    ('head_repo', 'run', 'head_repository', dict(id=v.REPO_ID, full_name='other/repo')),
    ('workflow_id', 'run', 'workflow_id', 42), ('workflow_path', 'run', 'path', '.github/workflows/other.yml'),
    ('attempt', 'run', 'run_attempt', 2), ('run_id', 'run', 'id', R+1), ('push', 'run', 'event', 'push'),
    ('wrong_source', 'run', 'head_sha', 'e'*40), ('wrong_branch', 'run', 'head_branch', 'other'),
    ('artifact_id', 'art', 'id', A+1), ('asset_role', 'art', 'name', 'other'), ('expired', 'art', 'expired', True),
    ('expired_date', 'art', 'expires_at', '2000-01-01T00:00:00Z'), ('outer_rest', 'art', 'digest', 'sha256:'+'f'*64),
    ('size', 'art', 'size_in_bytes', 999999999), ('signer', 'cert', 'buildSignerDigest', 'f'*40),
    ('signed_run', 'cert', 'runInvocationURI', INV+'0'), ('cert_ref', 'cert', 'sourceRepositoryRef', 'other'),
    ('selfhosted', 'cert', 'runnerEnvironment', 'self-hosted'), ('sbom', 'statement', 'predicateType', 'https://spdx.dev'),
    ('subject', 'statement', 'subject', [dict(name=v.TAR, digest=dict(sha256='f'*64))]),
]:
    negative(name, lambda self, t=target, k=key, val=new: getattr(self, t).__setitem__(k, val))
negative('warned_download', lambda s: s.notes[0].update(message="Artifact 'chatgpt-provider-android' digest validation failed."))
negative('warned_artifact_ids', lambda s: s.notes[0].update(message="Could not find the following artifact IDs: 459"))
negative('control_annotation', lambda s: s.notes[0].update(message="\x1b[31mbad"))
negative('missing_annotations', lambda s: s.notes.clear())
negative('other_checks_app', lambda s: s.check['app'].update(id=42))
negative('raw_zip', lambda s: setattr(s, 'raw', s.raw+b'x'))
negative('ambiguous_run_listing', lambda s: s.listing['artifacts'].append(s.art.copy()))
negative('empty_run_listing', lambda s: s.listing['artifacts'].clear())
negative('wrong_listing_id', lambda s: s.listing['artifacts'][0].update(id=A+1))
negative('wrong_listing_digest', lambda s: s.listing['artifacts'][0].update(digest='sha256:'+'f'*64))
negative('other_attestation_record', lambda s: s.record.update(bundle_url=s.record['bundle_url'].replace(f'/{AT}.', f'/{AT+1}.')))
negative('other_attestation_repository', lambda s: s.record.update(repository_id=42))
negative('other_attestation_bundle', lambda s: s.record['bundle']['dsseEnvelope'].update(payload='other'))
negative('ambiguous_attestation_record', lambda s: s.records['attestations'].append(s.record.copy()))
negative('untrusted_locator_host', lambda s: s.record.update(bundle_url=s.record['bundle_url'].replace('tmaproduction.blob.core.windows.net', 'example.invalid')))
negative('control_locator', lambda s: s.record.update(bundle_url='\x1b[31m'+s.record['bundle_url']))
negative('record_404', lambda s: setattr(s, 'denied', f'attestations/sha256:{INNER}'))
negative('absent_signed_invocation', lambda s: s.statement['predicate']['runDetails']['metadata'].clear())
negative('wrong_predicate_run', lambda s: s.statement['predicate']['runDetails']['metadata'].update(invocationId=INV+'1'))
negative('wrong_signed_commit', lambda s: s.statement['predicate']['buildDefinition']['resolvedDependencies'].clear())
negative('signed_repository', lambda s: s.statement['predicate']['buildDefinition']['internalParameters']['github'].update(repository_id='123'))
negative('other_artifact_run', lambda s: s.art['workflow_run'].update(id=R+1))
negative('missing_artifact', lambda s: setattr(s, 'denied', f'actions/artifacts/{A}'))
negative('missing_attestation', lambda s: setattr(s, 'denied', 'attestation'))
negative('unsigned_json', lambda s: setattr(s, 'results', [s.statement]))
negative('ambiguous_statement', lambda s: s.results.append(copy.deepcopy(s.results[0])))
negative('publish_ran', lambda s: s.jobs['jobs'][-1].update(conclusion='success'))


class TerminalSafety(unittest.TestCase):
    def test_gh_error_never_renders_received_terminal_controls(self):
        with tempfile.TemporaryDirectory() as tmp:
            fake = Path(tmp, 'gh')
            fake.write_text(f'#!{sys.executable}\nimport sys\nsys.stderr.write("\\x1b[31mDO_NOT_PRINT")\nraise SystemExit(1)\n')
            fake.chmod(0o700)
            code = 'import verify_provider_candidate as v; v.gh(["api", "unused"])'
            p = subprocess.run([sys.executable, '-B', '-c', code], cwd=Path(__file__).resolve().parent,
                               env={**os.environ, 'PATH':tmp+os.pathsep+os.environ['PATH']}, capture_output=True)
            self.assertNotIn(b'DO_NOT_PRINT', p.stdout+p.stderr)
            self.assertNotIn(b'\x1b', p.stdout+p.stderr)
            self.assertIn(b'GitHub verification or lookup failed: api', p.stderr)
            self.assertNotEqual(p.returncode, 0)


def shell_block(step):
    # Execute checked-in bodies; do not reimplement the workflow gates in Python.
    area = WF.split('      - name: '+step+'\n', 1)[1].split('        run: |\n', 1)[1]
    return '\n'.join(line[10:] for line in re.match(r'(?:          [^\n]*\n)+', area)[0].splitlines())


class Producer(unittest.TestCase):
    def test_shape(self):
        job = WF.split('  candidate-attestation:\n', 1)[1].split('  release:\n', 1)[0]
        self.assertNotIn('checkout@', job)
        self.assertNotIn('secrets.', job)
        self.assertIn('    permissions:\n      contents: read\n      id-token: write\n      attestations: write\n    env:', job)
        self.assertIn("inputs.candidate_attestation && !inputs.publish_release", job)
        self.assertIn("inputs.publish_release == true && !inputs.candidate_attestation", WF)
        self.assertIn('        default: false', WF.split('      candidate_attestation:',1)[1].split('      reviewed_sha:',1)[0])
        self.assertEqual(re.findall(r'uses: (\S+)', job), [
            'actions/download-artifact@d3f86a106a0bac45b974a628896c90dbdf5c8093',
            'actions/attest@1e69f48acb82d1966a394da916b4c1698aa569d6'])
        self.assertEqual(WF.count('id-token: write'), 1)
        self.assertEqual(WF.count('attestations: write'), 1)

    def test_admission_shell(self):
        env = dict(GITHUB_SHA=SHA, GITHUB_WORKFLOW_SHA=SHA, REVIEWED=SHA,
                   GITHUB_WORKFLOW_REF=v.BUILDER.removeprefix('https://github.com/'), GITHUB_REF=v.REF,
                   GITHUB_RUN_ATTEMPT='1', GITHUB_REPOSITORY=v.REPO, GITHUB_REPOSITORY_ID=str(v.REPO_ID), PUBLISH='false')
        shell = shell_block('Admit candidate dispatch')
        for change in [{}, {'PUBLISH':'true'}, {'GITHUB_RUN_ATTEMPT':'2'}, {'REVIEWED':'f'*40},
                       {'GITHUB_WORKFLOW_SHA':'f'*40}, {'GITHUB_REF':'refs/heads/other'},
                       {'GITHUB_REPOSITORY_ID':'42'}, {'GITHUB_WORKFLOW_REF':'bad'}]:
            with self.subTest(change=change):
                r = subprocess.run(['bash','-c',shell], env={**os.environ, **env, **change})
                self.assertEqual(r.returncode == 0, not change)

    def test_validate_subject(self):
        shell = shell_block('Validate exact subject without executing repository or artifact code')
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp, 'candidate')
            root.mkdir()
            (root/v.TAR).write_bytes(SUBJECT)
            (root/v.SIDECAR).write_text(f'{INNER}  {v.TAR}\n')
            def invoke():
                return subprocess.run(['bash','-c',shell], capture_output=True,
                                      env={**os.environ,'RUNNER_TEMP':tmp,'TAR_DIGEST':INNER}).returncode
            self.assertEqual(invoke(), 0)
            (root/v.SIDECAR).write_text('wrong\n')
            self.assertNotEqual(invoke(), 0)
            (root/v.SIDECAR).write_text(f'{INNER}  {v.TAR}\n')
            (root/'extra').touch()
            self.assertNotEqual(invoke(), 0)


if __name__ == '__main__':
    unittest.main(verbosity=2)
