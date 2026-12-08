#!/usr/bin/env python3
"""Review a supplied public OpenPGP certificate before an explicit user import.
The expected fingerprint MUST be independently verified with the upstream project.
No automatic trust assignment, keyserver search or signature bypass.
"""
import argparse
import os
import re
import subprocess
import tempfile
from pathlib import Path

GPG='/usr/bin/gpg'
def fingerprint(value):
    value=''.join(value.split()).upper()
    if not re.fullmatch(r'(?:[0-9A-F]{40}|[0-9A-F]{64})',value): raise ValueError('Full primary fingerprint required')
    return value

def parse_records(text):
    primaries=[]; pending=None
    for line in text.splitlines():
        parts=line.split(':')
        if parts[0] in ('sec','ssb'): raise ValueError('Secret key material not accepted')
        if parts[0]=='pub': pending=parts[1] if len(parts)>1 else ''
        elif parts[0]=='sub': pending=None
        elif parts[0]=='fpr' and pending is not None:
            if len(parts)<10: raise ValueError('Malformed fingerprint record')
            primaries.append((fingerprint(parts[9]),pending)); pending=None
    return primaries

def gpg(args,home=None,data=None,timeout=30):
    cmd=[GPG,'--no-options','--batch','--no-tty']
    if home is not None: cmd+=['--homedir',str(home)]
    p=subprocess.run(cmd+args,input=data,capture_output=True,timeout=timeout)
    if p.returncode: raise RuntimeError(p.stderr.decode(errors='replace')[:1500])
    return p.stdout

def verified_signer(status, expected, signer_id=None):
    """Accept only a valid detached signature chaining to the pinned primary."""
    bad={'BADSIG','ERRSIG','EXPSIG','EXPKEYSIG','REVKEYSIG','NO_PUBKEY','KEYEXPIRED','SIGEXPIRED','FAILURE','NODATA'}
    valid=[]
    for line in status.splitlines():
        if not line.startswith('[GNUPG:] '): continue
        fields=line[len('[GNUPG:] '):].split()
        if not fields: continue
        if fields[0] in bad: raise ValueError('Signature rejected: '+fields[0])
        if fields[0]=='VALIDSIG':
            args=fields[1:]
            if len(args) not in (9,10): raise ValueError('Malformed VALIDSIG')
            signer=fingerprint(args[0]); primary=fingerprint(args[9]) if len(args)==10 else signer
            valid.append((signer,primary))
    if len(valid)!=1 or valid[0][1]!=fingerprint(expected): raise ValueError('No unambiguous valid signature for the pinned primary')
    signer=valid[0][0]
    if signer_id is not None:
        signer_id=signer_id.upper()
        if not re.fullmatch(r'(?:[0-9A-F]{16}|[0-9A-F]{40}|[0-9A-F]{64})',signer_id): raise ValueError('Expected 16-hex signer ID or full signer fingerprint')
        if not signer.endswith(signer_id): raise ValueError('Signature is from a different signer')
    return signer

def verify_source(home,signature,archive,expected,signer_id=None):
    for path in (signature,archive):
        if path.is_symlink() or not path.is_file(): raise ValueError('Source and signature must be regular files')
    if signature.resolve()==archive.resolve(): raise ValueError('Source and signature must differ')
    status=gpg(['--no-auto-key-retrieve','--status-fd','1','--verify','--',str(signature.resolve()),str(archive.resolve())],home,timeout=180).decode('utf-8',errors='strict')
    return verified_signer(status,expected,signer_id)

def main():
    parser=argparse.ArgumentParser(description=__doc__); parser.add_argument('key_file',type=Path); parser.add_argument('expected_fingerprint',type=fingerprint); parser.add_argument('--import-key',action='store_true'); parser.add_argument('--signature',type=Path); parser.add_argument('--archive',type=Path); parser.add_argument('--signer-id'); a=parser.parse_args()
    if bool(a.signature)!=bool(a.archive) or (a.signer_id and not a.signature): parser.error('Supply --signature and --archive together; --signer-id requires both')
    if os.geteuid()==0: parser.error('Run as normal user')
    if a.key_file.is_symlink() or not a.key_file.is_file(): parser.error('A regular public key file is required')
    with a.key_file.open('rb') as f: data=f.read(1024*1024+1)
    if not data or len(data)>1024*1024: parser.error('Key file must be 1 byte to 1 MiB')
    with tempfile.TemporaryDirectory(prefix='aurora-pgp-review-') as tmp:
        # show-only rejects parse errors; temporary home avoids changing user keyring.
        text=gpg(['--with-colons','--import-options','show-only','--dry-run','--import'],tmp,data).decode(errors='strict')
        records=parse_records(text)
        if len(records)!=1 or records[0][0]!=a.expected_fingerprint: raise SystemExit('Blocked: wrong or multiple primary certificates')
        if records[0][1] in ('r','e','d','i'): raise SystemExit('Blocked: revoked, expired, disabled or invalid primary certificate')
        print('Primary fingerprint matched:',records[0][0]); print('Fingerprint match is not source signature verification.')
        if a.signature:
            gpg(['--import'],tmp,data)
            signer=verify_source(tmp,a.signature,a.archive,a.expected_fingerprint,a.signer_id)
            print('Source signature verified with pinned primary; actual signer:',signer)
        if not a.import_key: print('Review only. User keyring unchanged.'); return
        if not os.isatty(0) or input('Type the verified full primary fingerprint to import: ').strip().upper()!=a.expected_fingerprint: raise SystemExit('Cancelled')
        # Export public material from a disposable keyring, not the original blob.
        gpg(['--import'],tmp,data)
        public=gpg(['--export',a.expected_fingerprint],tmp)
        if not public: raise SystemExit('No public key exported')
        gpg(['--import-options','import-minimal','--import'],data=public)
        print('Public key imported. Re-run the normal signature verification; no trust level changed.')

if __name__=='__main__': main()
