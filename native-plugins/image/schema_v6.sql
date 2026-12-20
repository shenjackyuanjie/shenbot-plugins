-- 只登记来源与已归档参考图的位置范围，不复制图片或保存 CDN 地址。
CREATE TABLE {schema}.reference_sources (
    account bigint NOT NULL,
    room_id bigint NOT NULL,
    reply_message_id text NOT NULL CHECK (reply_message_id <> ''),
    job_id uuid NOT NULL REFERENCES {schema}.jobs(id) ON DELETE CASCADE,
    first_position integer NOT NULL CHECK (first_position >= 0),
    image_count integer NOT NULL CHECK (image_count BETWEEN 1 AND 5),
    PRIMARY KEY (account, room_id, reply_message_id)
);
CREATE INDEX reference_sources_by_job ON {schema}.reference_sources(job_id);
UPDATE {schema}.schema_version SET version=6;
