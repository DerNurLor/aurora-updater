import importlib.util
import sys
import unittest
from pathlib import Path
worker = Path(sys.argv.pop(1))
spec = importlib.util.spec_from_file_location('engine_v2_under_test', worker)
e = importlib.util.module_from_spec(spec)
spec.loader.exec_module(e)

def pkg(name, version='1', depends=(), provides=(), conflicts=(), replaces=(), make=(), check=()):
    return dict(name=name, version=version, depends=list(depends), provides=list(provides), conflicts=list(conflicts), replaces=list(replaces), make=list(make), check=list(check), arch='any', source='fixture')

def cmp(a,b):
    # Fixtures intentionally use single integer versions; this is not a pacman comparator.
    a,b=int(a),int(b)
    return (a>b)-(a<b)

class Regression(unittest.TestCase):
    def test_virtual_versioned(self):
        idx=e.Index([pkg('provider', provides=['virtual=2'])],cmp)
        self.assertEqual(idx.providers('virtual>=2'),['provider'])
        self.assertEqual(idx.providers('virtual>2'),[])
    def test_unversioned_not_versioned(self):
        idx=e.Index([pkg('provider', provides=['virtual'])],cmp)
        self.assertEqual(idx.providers('virtual'),['provider'])
        self.assertEqual(idx.providers('virtual>=1'),[])
    def test_existing_unrelated(self):
        p=pkg('broken',depends=['absent>=2'])
        r=e.simulate([p],[pkg('other')],cmp,[['broken','absent>=2']])
        self.assertTrue(r['approved'])
    def test_existing_touched(self):
        p=pkg('broken',depends=['absent>=2'])
        r=e.simulate([p],[pkg('broken','2',depends=['absent>=2'])],cmp,[['broken','absent>=2']])
        self.assertFalse(r['approved'])
    def test_reverse_dependency(self):
        old=[pkg('provider','2'),pkg('consumer',depends=['provider>=2'])]
        self.assertFalse(e.simulate(old,[pkg('provider','1')],cmp,[])['approved'])
    def test_conflict_reverse(self):
        self.assertFalse(e.simulate([pkg('old',conflicts=['new'])],[pkg('new')],cmp,[])['approved'])
    def test_collision_and_dedup(self):
        aur,repo=e.parse_plan(['AUR TARGET base package','AUR DEP base package'])
        self.assertEqual(aur['package'],('base',{'TARGET','DEP'}))
        self.assertFalse(repo)
        with self.assertRaises(e.EngineError):
            e.parse_plan(['AUR TARGET base package','REPO DEP extra package'])
    def test_baseline_mismatch(self):
        with self.assertRaises(e.EngineError):
            e.simulate([pkg('broken',depends=['absent'])],[],cmp,[])

if __name__=='__main__':
    unittest.main(verbosity=2)
