import importlib.util
import os
import tempfile
import unittest
from pathlib import Path
ROOT=Path(__file__).resolve().parents[1]
def load(name,path):
    spec=importlib.util.spec_from_file_location(name,path); module=importlib.util.module_from_spec(spec); spec.loader.exec_module(module); return module
pgp=load('pgp_review',ROOT/'tools/pgp_review.py')
PRIMARY='A'*40
SIGNER='B'*24+'316C1FACD62D07D9'
def valid(signer=SIGNER,primary=PRIMARY):
    return f'[GNUPG:] VALIDSIG {signer} 2026-12-08 1796730000 0 4 0 1 10 00 {primary}\n'
class SignerTests(unittest.TestCase):
    def test_subkey_bound_to_primary(self): self.assertEqual(pgp.verified_signer(valid(),PRIMARY,'316C1FACD62D07D9'),SIGNER)
    def test_wrong_primary(self):
        with self.assertRaises(ValueError): pgp.verified_signer(valid(primary='C'*40),PRIMARY)
    def test_wrong_signer(self):
        with self.assertRaises(ValueError): pgp.verified_signer(valid(),PRIMARY,'1234567890ABCDEF')
    def test_bad_signature_even_with_validsig(self):
        with self.assertRaises(ValueError): pgp.verified_signer(valid()+'[GNUPG:] BADSIG x\n',PRIMARY)
    def test_expired_key(self):
        with self.assertRaises(ValueError): pgp.verified_signer(valid()+'[GNUPG:] EXPKEYSIG x\n',PRIMARY)
    def test_multiple_signatures(self):
        with self.assertRaises(ValueError): pgp.verified_signer(valid()+valid(),PRIMARY)
    def test_short_signer_id_not_accepted(self):
        with self.assertRaises(ValueError): pgp.verified_signer(valid(),PRIMARY,'D62D07D9')
    def test_no_validsig(self):
        with self.assertRaises(ValueError): pgp.verified_signer('[GNUPG:] GOODSIG x\n',PRIMARY)
    def test_source_symlink_rejected(self):
        with tempfile.TemporaryDirectory() as d:
            p=Path(d)/'archive'; p.write_bytes(b'example'); s=Path(d)/'sig'; s.symlink_to(p)
            with self.assertRaises(ValueError): pgp.verify_source(Path(d),s,p,PRIMARY)
if __name__=='__main__': unittest.main(verbosity=2)
