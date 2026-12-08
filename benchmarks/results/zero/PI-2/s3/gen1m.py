import os, sys
root = sys.argv[1]
data = b'0' * 48
for g in range(100):
    for d in range(100):
        p = os.path.join(root, f'g{g:03d}', f'd{g*100+d:05d}')
        os.makedirs(p)
        for f in range(100):
            with open(os.path.join(p, f'f{f:03d}.txt'), 'wb') as fh:
                fh.write(data)
