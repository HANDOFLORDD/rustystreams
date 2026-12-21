const { DatabaseSync } = require('node:sqlite');
const path = require('path');
const dbPath = path.join(process.env.LOCALAPPDATA, 'RustyStreams', 'stremio.db');
const mode = process.argv[2] || 'inspect';
const db = new DatabaseSync(dbPath);
if (mode === 'complete-onboarding') {
  const row = db.prepare("SELECT value FROM settings WHERE key = 'app_config'").get();
  if (!row) { console.log('no app_config row'); process.exit(1); }
  const cfg = JSON.parse(row.value);
  cfg.onboarding_completed = true;
  db.prepare("UPDATE settings SET value = ? WHERE key = 'app_config'").run(JSON.stringify(cfg));
  console.log('updated app_config onboarding_completed=true');
} else {
  console.log(db.prepare("SELECT name FROM sqlite_master WHERE type='table'").all().map(r => r.name).join(', '));
  for (const row of db.prepare("SELECT key, substr(value, 1, 160) AS v FROM settings").all()) {
    console.log(row.key, '=>', row.v);
  }
}
db.close();
