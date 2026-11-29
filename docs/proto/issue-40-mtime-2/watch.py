"""試しのプロジェクトの tasks.yaml と goal.json を 250 ms ごとに見て、stat と中身の変化を JSONL に書く。"""
import hashlib, json, os, sys, time, glob
proj, out = sys.argv[1], sys.argv[2]
prev = {}
with open(out, 'a') as f:
    while not os.path.exists(os.path.join(os.path.dirname(proj), 'stop')):
        for path in [os.path.join(proj, '.takt', 'tasks.yaml')] + glob.glob(os.path.join(proj, '.takt', 'goals', '*', 'goal.json')):
            try:
                st = os.stat(path); data = open(path, 'rb').read()
            except OSError:
                continue
            key = (st.st_ino, st.st_mtime_ns, st.st_size); sha = hashlib.sha256(data).hexdigest()[:16]
            p = prev.get(path)
            if p is None or p != (key, sha):
                f.write(json.dumps({'t': time.time(), 'file': os.path.basename(os.path.dirname(path)) if path.endswith('goal.json') else 'tasks.yaml', 'stat_changed': p is None or p[0] != key, 'content_changed': p is None or p[1] != sha}) + '\n'); f.flush()
                prev[path] = (key, sha)
        time.sleep(0.25)
