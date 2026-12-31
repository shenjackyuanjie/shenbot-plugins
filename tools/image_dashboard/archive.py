"""只读查询绘图插件的归档。禁止调用插件的初始化、迁移、请求和发送入口。"""

import math
import os
import time
import tomllib
from pathlib import Path

import psycopg
import yaml
from psycopg.rows import dict_row


def config(path):
    doc = tomllib.loads(path.read_text(encoding="utf-8-sig"))
    return doc.get("main", doc)


def masked(value):
    name, at, domain = str(value or "").partition("@")
    if not name:
        return "未记录"
    tail = name[-2:] if len(name) > 5 else ""
    return name[: min(2, len(name) // 2)] + "•••" + tail + at + domain


def subscription(c):
    # 对齐 ext-common/src/dsh.rs：固定邮箱只能精确命中一次，绝不回退。
    pin = c.get("dsh_account_email", "").strip()
    result = {
        "mode": "固定邮箱" if pin else "跟随 DSH",
        "email": masked(pin),
        "state": "未读取",
    }
    home = (
        c.get("dsh_home", "").strip() or os.getenv("DSH_HOME", "").strip() or "~/.dsh"
    )
    try:
        with (Path(home).expanduser() / ".credentials.yaml").open("rb") as f:
            data = f.read(4194305)
        if len(data) > 4194304:
            raise ValueError
        root = yaml.safe_load(data.decode("utf-8-sig"))
        record = root["records"]["codex-subscription/accounts"]
        payload = record["payload"]
        if root["version"] != 1 or record["kind"] != "grant" or payload["version"] != 1:
            raise ValueError
        accounts = payload["accounts"]
        if pin:
            hits = [
                a
                for a in accounts
                if a.get("credential", {}).get("email", "").strip().lower()
                == pin.lower()
            ]
        else:
            hits = [a for a in accounts if a.get("id") == payload["activeId"]]
        if len(hits) != 1:
            return {**result, "state": "匹配不唯一" if hits else "未匹配账号"}
        cred = hits[0]["credential"]
        result["email"] = masked(cred.get("email"))
        if cred.get("type") != "oauth" or not all(
            cred.get(k, "").strip() for k in ("access", "accountId")
        ):
            raise ValueError
        expires = cred["expires"]
        if (
            not isinstance(expires, (int, float))
            or not math.isfinite(expires)
            or not 0 < expires < 253402300800000
        ):
            raise ValueError
        result.update(
            expires=expires,
            state="本地有效" if expires > time.time() * 1000 else "已过期",
        )
    except FileNotFoundError:
        result["state"] = "无登录记录"
    except (
        OSError,
        KeyError,
        AttributeError,
        RuntimeError,
        ValueError,
        TypeError,
        yaml.YAMLError,
    ):
        result["state"] = "登录信息不可用"
    return result


def settings(path, c):
    try:
        Path(str(path) + ".image-off").lstat()
        switch = "已关闭"
    except FileNotFoundError:
        switch = "已开启"
    except OSError:
        switch = "无法读取"
    backend = c.get("image_backend", "").strip() or "codex"
    text = c.get("text_backend", "").strip() or "deepseek"

    def channel(name, key, default, secret):
        return {
            "name": name,
            "model": c.get(key, "").strip() or default,
            "configured": bool(c.get(secret, "").strip()) if secret else None,
        }

    return {
        "switch": switch,
        "parallel": c.get("image_concurrency", 3),
        "queue": c.get("image_queue_limit", 5),
        "groups": len(set(map(abs, c.get("allowed_groups", [])))),
        "login": subscription(c) if backend == "codex" else None,
        "channels": [
            channel(
                backend,
                backend + "_image_model",
                "gpt-image-2.6-flare",
                "openai_image_api_key" if backend == "openai" else None,
            ),
            channel(
                "gemini", "gemini_image_model", "gemini-nano-banana-3", "gemini_api_key"
            ),
            channel("moss", "moss_image_model", "moss-image-sft-1.0", "moss_api_key"),
            channel(
                text,
                text + "_model" if text == "deepseek" else "openai_text_model",
                "deepseek-flash" if text == "deepseek" else "gpt-6-luna",
                "deepseek_api_key" if text == "deepseek" else "openai_text_api_key",
            ),
        ],
    }


def connect(c):
    return psycopg.connect(
        c["pg_connection"],
        row_factory=dict_row,
        connect_timeout=4,
        options="-c default_transaction_read_only=on -c statement_timeout=8000 -c timezone=UTC",
    )


def summary(db):
    row = db.execute("""
        SELECT count(*) jobs, count(*) FILTER (WHERE state='succeeded') succeeded,
        count(*) FILTER (WHERE state IN ('failed','unknown')) issues,
        count(*) FILTER (WHERE state='awaiting_confirmation' AND expires_at>now()) pending,
        count(*) FILTER (WHERE state='expired' OR (state='awaiting_confirmation' AND expires_at<=now())) expired,
        count(*) FILTER (WHERE state='generating') generating,
        count(DISTINCT room_id) rooms, max(updated_at) latest
        FROM codex.jobs""").fetchone()
    row.update(
        db.execute("""
        SELECT count(*) originals,coalesce(sum(a.bytes),0) AS size,
        count(*) FILTER(WHERE j.state<>'succeeded') unusual
        FROM codex.job_assets x JOIN codex.assets a USING(sha256)
        JOIN codex.jobs j ON j.id=x.job_id WHERE x.role='original'""").fetchone()
    )
    row["bots"] = [
        str(r["account"])
        for r in db.execute("SELECT DISTINCT account FROM codex.jobs ORDER BY account")
    ]
    return row


# 生成状态与是否已有原图是两个维度。优先关联创建原图的那次请求。
BASE = """
 SELECT j.id,j.created_at,j.updated_at,j.generation_attempt,j.expires_at,
 j.image_params->>'diff_id' AS diff_id,
 CASE WHEN j.state='awaiting_confirmation' AND j.expires_at<=now() THEN 'expired' ELSE j.state END state,
 j.state IN ('reviewing','generating') AND j.updated_at < now()-interval '30 minutes' AS stale,
 coalesce(r.provider,nullif(j.execution_config->>'image_backend',''),'codex') provider,
 coalesce(r.model,j.execution_config->>'image_model') model,
 round(extract(epoch FROM r.finished_at-r.started_at)::numeric,1)::float seconds,
 j.original_prompt, j.reviewed_prompt, j.account,j.sender_id,j.room_id,
 a.width,a.height,a.bytes,a.media_type,r.finished_at,
 (SELECT count(*) FROM codex.job_assets z WHERE z.job_id=j.id AND z.role='reference') refs
 FROM codex.jobs j
 LEFT JOIN codex.job_assets x ON j.id=x.job_id AND x.role='original' AND x.position=0
 LEFT JOIN codex.assets a USING(sha256)
 LEFT JOIN LATERAL (SELECT provider,model,started_at,finished_at FROM codex.requests
    WHERE job_id=j.id AND stage='generate' ORDER BY (id=x.request_id) DESC,started_at DESC LIMIT 1) r ON true
"""


def jobs(db, params):
    gallery = params.get("view", "gallery") == "gallery"
    filters = ["width IS NOT NULL"] if gallery else ["true"]
    args = []
    for key in ("provider", "state"):
        val = params.get(key, "")
        if val == "diff" and key == "state":
            filters.append("diff_id IS NOT NULL")
        elif val == "issues" and key == "state":
            filters.append("state IN ('failed','unknown')")
        elif val == "unusual" and key == "state":
            filters.append("width IS NOT NULL AND state<>'succeeded'")
        elif val:
            filters.append(key + "=%s")
            args.append(val)
    term = params.get("q", "").strip()[:120].lower()
    if term:
        filters.append(
            "strpos(lower(concat_ws(' ',id::text,diff_id,original_prompt,reviewed_prompt,model)),%s)>0"
        )
        args.append(term)
    if params.get("days") in ("1", "7", "30"):
        filters.append(
            "coalesce(finished_at,created_at)>=now()-(%s * interval '1 day')"
        )
        args.append(int(params["days"]))
    limit = 24
    page = max(1, min(1000000, int(params.get("page", 1))))
    order = "coalesce(finished_at,updated_at)" if gallery else "created_at"
    sql = (
        """SELECT id,diff_id,created_at,updated_at,state,stale,provider,model,seconds,width,height,bytes,
        media_type,refs,finished_at,left(original_prompt,140) prompt,count(*) OVER() total
        FROM ("""
        + BASE
        + ") records WHERE "
        + " AND ".join(filters)
        + " ORDER BY "
        + order
        + " DESC,id DESC LIMIT %s OFFSET %s"
    )
    rows = db.execute(sql, [*args, limit, (page - 1) * limit]).fetchall()
    if not rows and page > 1:
        return jobs(db, {**params, "page": 1})
    return {
        "items": rows,
        "page": page,
        "limit": limit,
        "total": rows[0]["total"] if rows else 0,
    }


def detail(db, job):
    row = db.execute(BASE + " WHERE j.id=%s", (job,)).fetchone()
    if not row:
        return None
    if row["diff_id"]:
        row["comparison"] = db.execute(
            "SELECT id,state,stale,model,provider,seconds,width,height FROM ("
            + BASE
            + """ WHERE j.image_params->>'diff_id'=%s AND j.account=%s AND j.room_id=%s AND j.sender_id=%s
                AND j.original_prompt=%s AND j.reviewed_prompt IS NOT DISTINCT FROM %s
            ) siblings ORDER BY CASE provider WHEN 'gemini' THEN 2 WHEN 'moss' THEN 3 ELSE 1 END LIMIT 3""",
            (
                row["diff_id"],
                row["account"],
                row["room_id"],
                row["sender_id"],
                row["original_prompt"],
                row["reviewed_prompt"],
            ),
        ).fetchall()
    for key in ("account", "sender_id", "room_id"):
        row[key] = str(row[key])
    # 只返回审核和润色的展示字段，绝不把整个响应、加密字段或图片载荷发给浏览器。
    row["steps"] = db.execute(
        """SELECT provider,stage,model,state,http_status,started_at,finished_at,
        generation_attempt,error_code,
        CASE WHEN stage IN ('pre_review','rewrite','post_review') THEN
          jsonb_strip_nulls(jsonb_build_object(
            'input', request_payload->>'prompt',
            'thinking', request_payload#>>'{body,thinking,type}',
            'effort', coalesce(request_payload#>>'{body,reasoning_effort}',request_payload#>>'{body,reasoning,effort}'),
            'decision', response_payload->>'decision',
            'reason', response_payload->>'reason',
            'rewrite', response_payload->>'prompt',
            'thought', response_payload#>>'{response,choices,0,message,reasoning_content}',
            'summary', jsonb_path_query_array(response_payload->'response',
                '$.output[*] ? (@.type == "reasoning").summary[*].text'),
            'text', response_payload#>>'{response,choices,0,message,content}',
            'messages', jsonb_path_query_array(response_payload->'response',
                '$.output[*] ? (@.type == "message").content[*].text'),
            'tool', coalesce(response_payload#>>'{response,choices,0,message,tool_calls,0,function,name}',
                jsonb_path_query_first(response_payload->'response','$.output[*] ? (@.type == "function_call").name') #>> '{}'),
            'arguments', coalesce(response_payload#>>'{response,choices,0,message,tool_calls,0,function,arguments}',
                jsonb_path_query_first(response_payload->'response','$.output[*] ? (@.type == "function_call").arguments') #>> '{}')
          )) END AS audit
        FROM codex.requests WHERE job_id=%s ORDER BY started_at""",
        (job,),
    ).fetchall()
    row["assets"] = db.execute(
        """SELECT role,position,width,height,bytes,media_type FROM codex.job_assets
        JOIN codex.assets USING(sha256) WHERE job_id=%s ORDER BY role,position""",
        (job,),
    ).fetchall()
    return row


def asset(db, job, role, position):
    return db.execute(
        """SELECT a.media_type,a.data FROM codex.job_assets x JOIN codex.assets a USING(sha256)
        WHERE x.job_id=%s AND x.role=%s AND x.position=%s""",
        (job, role, position),
        binary=True,
    ).fetchone()
