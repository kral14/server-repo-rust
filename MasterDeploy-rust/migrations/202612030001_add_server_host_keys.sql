-- Phase B Batch 2: Server SSH Host-Key etibar və doğrulama sütunları
ALTER TABLE servers ADD COLUMN host_key_status TEXT NOT NULL DEFAULT 'unverified';
ALTER TABLE servers ADD COLUMN host_key_algorithm TEXT;
ALTER TABLE servers ADD COLUMN host_key_fingerprint TEXT;
ALTER TABLE servers ADD COLUMN host_key_public TEXT;
ALTER TABLE servers ADD COLUMN host_key_trusted_at DATETIME;
ALTER TABLE servers ADD COLUMN host_key_last_seen_at DATETIME;
ALTER TABLE servers ADD COLUMN host_key_mismatch_fingerprint TEXT;
ALTER TABLE servers ADD COLUMN host_key_mismatch_algorithm TEXT;
ALTER TABLE servers ADD COLUMN host_key_mismatch_public TEXT;

UPDATE servers SET host_key_status = 'local' WHERE lower(trim(ip)) = 'local';
UPDATE servers SET host_key_status = 'unverified' WHERE lower(trim(ip)) != 'local' AND (host_key_status IS NULL OR host_key_status = '' OR host_key_status = 'local');
