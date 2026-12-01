use std::{collections::HashMap, num::TryFromIntError};

use async_trait::async_trait;
use chrono::{DateTime, Duration, Utc};
use arbiter_core::*;
use sqlx::{Pool, Postgres};
use uuid::Uuid;

pub mod migrate;

pub struct PgStore {
    pool: Pool<Postgres>,
    node_id: uuid::Uuid,
}

impl Store for PgStore {}

// TODO: when to delete runs for job id:
// TODO: Change -> Action
// TODO: Job disabled -> Delete queued runs
// TODO: Schedule changed -> Delete queued runs
// TODO: runner_type changed -> Delete queued runs
// TODO: runner config changed -> Delete queued runs
// TODO: job deleted -> Delete all runs
// TODO: misfire policy changed	-> Optional: likely delete queued
// TODO: env vars changed -> Delete queued runs

pub trait UnwrapHelper<T> {
    fn expected_value(self, field: impl AsRef<str>) -> Result<T>;
}

impl<T> UnwrapHelper<T> for Option<T> {
    fn expected_value(self, field: impl AsRef<str>) -> Result<T> {
        self.ok_or_else(|| {
            let msg = format!("Missing field {}", field.as_ref());
            tracing::error!("configuration error: {msg}");
            ArbiterError::DatabaseError(msg)
        })
    }
}

impl PgStore {
    /// Connects to the database at `url`, after bringing its schema up to date (see
    /// [`migrate`]). An empty database gets the whole schema this way. Every migration is
    /// applied at once, whatever other nodes are running: for tests and tools. A node
    /// connects through [`Self::start`].
    pub async fn new(url: &str) -> Result<Self> {
        migrate::migrate(url).await?;
        Self::connect(url).await
    }

    /// Connects the node `me` to the database at `url`. Its schema is brought up to date
    /// first, which waits for as long as nodes of an older build are running that a
    /// pending migration would break (see [`migrate`]). When this returns the node is on
    /// record in the registry as running.
    pub async fn start(url: &str, me: &NodeInfo) -> Result<Self> {
        let retry_every = std::time::Duration::from_secs(NODE_REPORT_SECS);
        migrate::migrate_when_clear(url, migrate::Plan::built_in(), me, retry_every).await?;
        Self::connect(url).await
    }

    async fn connect(url: &str) -> Result<Self> {
        let pool = Pool::<Postgres>::connect(url)
            .await
            .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;
        Ok(Self {
            pool,
            node_id: uuid::Uuid::new_v4(),
        })
    }

    pub fn pool(&self) -> &Pool<Postgres> {
        &self.pool
    }

    /// Fire a best-effort change notification on a Postgres channel (no payload).
    async fn pg_notify_channel(&self, channel: &str) {
        let _ = sqlx::query("SELECT pg_notify($1, '')")
            .bind(channel)
            .execute(&self.pool)
            .await;
    }

    /// Resolve on the next notification for a channel. On a connection/subscribe failure
    /// it returns `pending` so the caller's backstop poll drives instead of hot-looping.
    async fn pg_await_channel(&self, channel: &str) {
        match sqlx::postgres::PgListener::connect_with(&self.pool).await {
            Ok(mut listener) => {
                if listener.listen(channel).await.is_ok() {
                    let _ = listener.recv().await;
                } else {
                    std::future::pending::<()>().await
                }
            }
            Err(_) => std::future::pending::<()>().await,
        }
    }

    pub async fn new_dev_pool(&self) -> sqlx::Result<Pool<Postgres>> {
        let pool =
            Pool::<Postgres>::connect("postgres://arbiter:arbiter@localhost:5432/arbiter").await?;
        Ok(pool)
    }

    async fn load_env_for_job(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        job_id: Uuid,
    ) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query!(
            r#"
            SELECT key, value
            FROM job_env_vars
            WHERE job_id = $1
            "#,
            job_id
        )
        .fetch_all(&mut **tx)
        .await?;

        Ok(rows.into_iter().map(|r| (r.key, r.value)).collect())
    }

    async fn invalidate_queued_runs(&self, job_id: Uuid) -> Result<u64> {
        let res = sqlx::query!(
            r#"
            DELETE FROM job_runs
            WHERE job_id = $1
            AND state IN ('queued', 'armed')
            "#,
            job_id
        )
        .execute(&self.pool)
        .await?;

        Ok(res.rows_affected() as u64)
    }

    async fn load_jobspec_full(&self, job_id: Uuid, scope: Option<Uuid>) -> Result<JobSpec> {
        // identical structure + joins as list_enabled_cron_jobs
        // but filtering WHERE j.id = $1 (and an optional tenant scope)
        // reuse Option::expected_value for required runner fields

        let rows = sqlx::query!(
            r#"
            SELECT
                j.id,
                j.name,
                j.schedule_cron,
                j.enabled,
                j.runner_type,
                j.max_concurrency,
                j.misfire_policy,
                j.max_attempts,
                j.backoff_strategy,
                j.backoff_base_secs,
                j.backoff_cap_secs,
                j.prearm_secs,

                s.command        AS "shell_command?",
                s.working_dir    AS "shell_working_dir?",
                s.timeout_sec    AS "shell_timeout_sec?",

                h.method         AS "http_method?",
                h.url            AS "http_url?",
                h.headers        AS "http_headers?",
                h.body           AS "http_body?",
                h.timeout_sec    AS "http_timeout_sec?",

                pg.config_id     AS "pg_config_id?",
                pg.query         AS "pg_query?",
                pg.timeout_sec   AS "pg_timeout_sec?",

                my.config_id     AS "my_config_id?",
                my.query         AS "my_query?",
                my.timeout_sec   AS "my_timeout_sec?",

                py.module        AS "py_module?",
                py.class_name    AS "py_class_name?",
                py.timeout_sec   AS "py_timeout_sec?",

                nd.module        AS "node_module?",
                nd.function_name AS "node_function_name?",
                nd.timeout_sec   AS "node_timeout_sec?"

            FROM jobs j
            LEFT JOIN job_runner_shell  s   ON s.job_id  = j.id
            LEFT JOIN job_runner_http   h   ON h.job_id  = j.id
            LEFT JOIN job_runner_pgsql  pg  ON pg.job_id = j.id
            LEFT JOIN job_runner_mysql  my  ON my.job_id = j.id
            LEFT JOIN job_runner_python py  ON py.job_id = j.id
            LEFT JOIN job_runner_node   nd  ON nd.job_id = j.id
            WHERE j.id = $1
              AND j.deleted_at IS NULL
              AND ($2::uuid IS NULL OR j.tenant_id = $2)
            "#,
            job_id,
            scope
        )
        .fetch_optional(&self.pool)
        .await
        .inspect_err(|e| {
            eprintln!("{:#?}", e.as_database_error());
            eprintln!("{:#?}", e);
            eprintln!("{}", e);
        })?;

        let r = rows.ok_or_else(|| ArbiterError::NotFound(format!("job {} not found", job_id)))?;

        let runner_cfg = match r.runner_type.as_str() {
            "shell" => {
                let command = r.shell_command.expected_value("shell_command")?;

                RunnerConfig::Shell {
                    command,
                    working_dir: r.shell_working_dir,
                    timeout_sec: r.shell_timeout_sec.map(|x| x as u32),
                }
            }
            "http" => {
                let method = r.http_method.expected_value("http_method")?;
                let url = r.http_url.expected_value("http_url")?;

                let headers = match r.http_headers {
                    Some(headers_json) => {
                        let v: serde_json::Value = headers_json;
                        match serde_json::from_value(v) {
                            Ok(map) => Some(map),
                            Err(e) => {
                                tracing::error!(
                                    "invalid HTTP headers JSON for job {}: {}",
                                    r.id,
                                    e
                                );
                                return Err(ArbiterError::DatabaseError(
                                    "invalid http headers json".to_string(),
                                ));
                            }
                        }
                    }
                    None => None,
                };

                RunnerConfig::Http {
                    method,
                    url,
                    headers,
                    body: r.http_body,
                    timeout_sec: r.http_timeout_sec.map(|x| x as u32),
                }
            }
            "pgsql" => {
                let config_id = r.pg_config_id.expected_value("pg_config_id")?;
                let query = r.pg_query.expected_value("pg_query")?;

                RunnerConfig::PgSql {
                    config_id,
                    query,
                    timeout_sec: r.pg_timeout_sec.map(|x| x as u32),
                }
            }
            "mysql" => {
                let config_id = r.my_config_id.expected_value("my_config_id")?;
                let query = r.my_query.expected_value("my_query")?;

                RunnerConfig::MySql {
                    config_id,
                    query,
                    timeout_sec: r.my_timeout_sec.map(|x| x as u32),
                }
            }
            "python" => {
                let module = r.py_module.expected_value("py_module")?;
                let class_name = r.py_class_name.expected_value("py_class_name")?;

                RunnerConfig::Python {
                    module,
                    class_name,
                    timeout_sec: r.py_timeout_sec.map(|x| x as u32),
                }
            }
            "node" => {
                let module = r.node_module.expected_value("node_module")?;
                let function_name = r.node_function_name.expected_value("node_function_name")?;

                RunnerConfig::Node {
                    module,
                    function_name,
                    timeout_sec: r.node_timeout_sec.map(|x| x as u32),
                }
            }
            other => {
                tracing::error!("unknown runner_type '{}' for job {}", other, r.id);
                return Err(ArbiterError::DatabaseError(format!(
                    "unknown runner_type '{}' for job {}",
                    other, r.id
                )));
            }
        };
        let misfire_policy = r.misfire_policy.parse()?;

        Ok(JobSpec {
            id: r.id,
            name: r.name,
            schedule_cron: r.schedule_cron,
            enabled: r.enabled,
            runner_cfg,
            max_concurrency: r.max_concurrency as u32,
            misfire_policy,
            max_attempts: r.max_attempts as u32,
            backoff_strategy: r.backoff_strategy.parse()?,
            backoff_base_secs: r.backoff_base_secs as u32,
            backoff_cap_secs: r.backoff_cap_secs as u32,
            prearm_secs: r.prearm_secs as u32,
        })
    }

    async fn build_snapshot_for_job(
        &self,
        tx: &mut sqlx::Transaction<'_, Postgres>,
        job_id: Uuid,
    ) -> Result<ExecutableConfigSnapshot> {
        let rec = sqlx::query!(
            r#"
            SELECT
                j.id,
                j.name,
                j.runner_type,

                -- shell
                s.command        AS "shell_command?",
                s.working_dir    AS "shell_working_dir?",
                s.timeout_sec    AS "shell_timeout_sec?",

                -- http
                h.method         AS "http_method?",
                h.url            AS "http_url?",
                h.headers        AS "http_headers?",
                h.body           AS "http_body?",
                h.timeout_sec    AS "http_timeout_sec?",

                -- pgsql job-side
                pg.config_id     AS "pg_config_id?",
                pg.query         AS "pg_query?",
                pg.timeout_sec   AS "pg_timeout_sec?",

                -- pgsql config-side
                pgcfg.name       AS "pg_config_name?",
                pgcfg.host       AS "pg_host?",
                pgcfg.port       AS "pg_port?",
                pgcfg.username   AS "pg_username?",
                pgcfg.password_secret AS "pg_password_secret?",
                pgcfg.database   AS "pg_database?",
                pgcfg.deleted_at AS "pg_deleted_at?",

                -- mysql job-side
                my.config_id     AS "my_config_id?",
                my.query         AS "my_query?",
                my.timeout_sec   AS "my_timeout_sec?",

                -- mysql config-side
                mycfg.name       AS "my_config_name?",
                mycfg.host       AS "my_host?",
                mycfg.port       AS "my_port?",
                mycfg.username   AS "my_username?",
                mycfg.password_secret AS "my_password_secret?",
                mycfg.database   AS "my_database?",
                mycfg.deleted_at AS "my_deleted_at?",

                -- python
                py.module        AS "py_module?",
                py.class_name    AS "py_class_name?",
                py.timeout_sec   AS "py_timeout_sec?",

                -- node
                nd.module        AS "node_module?",
                nd.function_name AS "node_function_name?",
                nd.timeout_sec   AS "node_timeout_sec?"

            FROM jobs j
            LEFT JOIN job_runner_shell   s    ON s.job_id   = j.id
            LEFT JOIN job_runner_http    h    ON h.job_id   = j.id
            LEFT JOIN job_runner_pgsql   pg   ON pg.job_id  = j.id
            LEFT JOIN pgsql_configs      pgcfg ON pgcfg.id  = pg.config_id
            LEFT JOIN job_runner_mysql   my   ON my.job_id  = j.id
            LEFT JOIN mysql_configs      mycfg ON mycfg.id  = my.config_id
            LEFT JOIN job_runner_python  py   ON py.job_id  = j.id
            LEFT JOIN job_runner_node    nd   ON nd.job_id  = j.id
            WHERE j.id = $1
              AND j.deleted_at IS NULL
            "#,
            job_id
        )
        .fetch_optional(&mut **tx)
        .await?;

        let rec = match rec {
            Some(r) => r,
            None => {
                return Err(ArbiterError::NotFound(format!(
                    "tried to claim run for non-existent or deleted job {}",
                    job_id
                )));
            }
        };

        // Load env vars once
        let env = HashMap::from_iter(self.load_env_for_job(tx, job_id).await?.into_iter());

        match rec.runner_type.as_str() {
            "shell" => {
                let command = rec.shell_command.expected_value("shell_command")?;
                Ok(ExecutableConfigSnapshot {
                    name: None,
                    job_name: rec.name,
                    meta: ExecutableConfigSnapshotMeta::Shell {
                        command,
                        working_dir: rec.shell_working_dir,
                        timeout_sec: rec.shell_timeout_sec.map(|x| x as u32),
                        env,
                    },
                })
            }

            "http" => {
                let method = rec.http_method.expected_value("http_method")?;
                let url = rec.http_url.expected_value("http_url")?;

                // headers are optional
                let headers = match rec.http_headers {
                    Some(json) => {
                        let v: serde_json::Value = json;
                        match serde_json::from_value(v) {
                            Ok(map) => map,
                            Err(e) => {
                                tracing::error!(
                                    "invalid HTTP headers JSON for job {}: {}",
                                    job_id,
                                    e
                                );
                                return Err(ArbiterError::DatabaseError(
                                    "invalid http headers json".to_string(),
                                ));
                            }
                        }
                    }
                    None => HashMap::new(),
                };

                Ok(ExecutableConfigSnapshot {
                    name: None,
                    job_name: rec.name,
                    meta: ExecutableConfigSnapshotMeta::Http {
                        method,
                        url,
                        headers,
                        body: rec.http_body,
                        timeout_sec: rec.http_timeout_sec.map(|x| x as u32),
                    },
                })
            }

            "pgsql" => {
                let config_id = rec.pg_config_id.expected_value("pg_config_id")?;
                if rec.pg_deleted_at.is_some() {
                    let msg = format!("pgsql config {} is soft-deleted", config_id);
                    tracing::error!("{msg}");
                    return Err(ArbiterError::DatabaseError(msg));
                }

                let query = rec.pg_query.expected_value("pg_query")?;
                let host = rec.pg_host.expected_value("pg_host")?;
                let port_i32 = rec.pg_port.expected_value("pg_port")?;
                let port: u16 = port_i32
                    .try_into()
                    .map_err(|e: TryFromIntError| ArbiterError::ValidationError(e.to_string()))?;

                let username = rec.pg_username.expected_value("pg_username")?;
                let password_secret = rec
                    .pg_password_secret
                    .expected_value("pg_password_secret")?;
                let database = rec.pg_database.expected_value("pg_database")?;
                let config_name = rec.pg_config_name.expected_value("pg_config_name")?;

                Ok(ExecutableConfigSnapshot {
                    name: Some(config_name),
                    job_name: rec.name,
                    meta: ExecutableConfigSnapshotMeta::PgSql {
                        host,
                        port,
                        username,
                        password_secret,
                        database,
                        query,
                        timeout_sec: rec.pg_timeout_sec.map(|x| x as u32),
                    },
                })
            }

            "mysql" => {
                let config_id = rec.my_config_id.expected_value("my_config_id")?;
                if rec.my_deleted_at.is_some() {
                    let msg = format!("mysql config {} is soft-deleted", config_id);
                    tracing::error!("{msg}");
                    return Err(ArbiterError::DatabaseError(msg));
                }

                let query = rec.my_query.expected_value("my_query")?;
                let host = rec.my_host.expected_value("my_host")?;
                let port_i32 = rec.my_port.expected_value("my_port")?;
                let port: u16 = port_i32
                    .try_into()
                    .map_err(|e: TryFromIntError| ArbiterError::ValidationError(e.to_string()))?;

                let username = rec.my_username.expected_value("my_username")?;
                let password_secret = rec
                    .my_password_secret
                    .expected_value("my_password_secret")?;
                let database = rec.my_database.expected_value("my_database")?;
                let config_name = rec.my_config_name.expected_value("my_config_name")?;

                Ok(ExecutableConfigSnapshot {
                    name: Some(config_name),
                    job_name: rec.name,
                    meta: ExecutableConfigSnapshotMeta::MySql {
                        host,
                        port,
                        username,
                        password_secret,
                        database,
                        query,
                        timeout_sec: rec.my_timeout_sec.map(|x| x as u32),
                    },
                })
            }

            "python" => {
                let module = rec.py_module.expected_value("py_module")?;
                let class_name = rec.py_class_name.expected_value("py_class_name")?;

                Ok(ExecutableConfigSnapshot {
                    name: None,
                    job_name: rec.name,
                    meta: ExecutableConfigSnapshotMeta::Python {
                        module,
                        class_name,
                        timeout_sec: rec.py_timeout_sec.map(|x| x as u32),
                        env,
                    },
                })
            }

            "node" => {
                let module = rec.node_module.expected_value("node_module")?;
                let function_name = rec
                    .node_function_name
                    .expected_value("node_function_name")?;

                Ok(ExecutableConfigSnapshot {
                    name: None,
                    job_name: rec.name,
                    meta: ExecutableConfigSnapshotMeta::Node {
                        module,
                        function_name,
                        timeout_sec: rec.node_timeout_sec.map(|x| x as u32),
                        env,
                    },
                })
            }

            other => {
                tracing::error!(
                    "runner_type '{}' not yet supported in build_snapshot_for_job",
                    other
                );
                Err(ArbiterError::DatabaseError(format!(
                    "runner_type '{}' not yet supported for snapshots",
                    other
                )))
            }
        }
    }

    pub async fn heartbeat(&self, worker_id: Uuid) -> sqlx::Result<()> {
        sqlx::query!(
            r#"
            UPDATE workers
            SET last_seen = now(), active = true
            WHERE id = $1
            "#,
            worker_id
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }
}

#[async_trait]
impl JobStore for PgStore {
    async fn list_enabled_cron_jobs(&self) -> Result<Vec<JobSpec>> {
        let rows = sqlx::query!(
            r#"
            SELECT
                j.id,
                j.name,
                j.schedule_cron,
                j.enabled,
                j.runner_type,
                j.max_concurrency,
                j.misfire_policy,
                j.max_attempts,
                j.backoff_strategy,
                j.backoff_base_secs,
                j.backoff_cap_secs,
                j.prearm_secs,

                s.command        AS shell_command,
                s.working_dir    AS shell_working_dir,
                s.timeout_sec    AS shell_timeout_sec,

                h.method         AS http_method,
                h.url            AS http_url,
                h.headers        AS http_headers,
                h.body           AS http_body,
                h.timeout_sec    AS http_timeout_sec,

                pg.config_id     AS pg_config_id,
                pg.query         AS pg_query,
                pg.timeout_sec   AS pg_timeout_sec,

                my.config_id     AS my_config_id,
                my.query         AS my_query,
                my.timeout_sec   AS my_timeout_sec,

                py.module        AS py_module,
                py.class_name    AS py_class_name,
                py.timeout_sec   AS py_timeout_sec,

                nd.module        AS node_module,
                nd.function_name AS node_function_name,
                nd.timeout_sec   AS node_timeout_sec

            FROM jobs j
            LEFT JOIN job_runner_shell  s   ON s.job_id  = j.id
            LEFT JOIN job_runner_http   h   ON h.job_id  = j.id
            LEFT JOIN job_runner_pgsql  pg  ON pg.job_id = j.id
            LEFT JOIN job_runner_mysql  my  ON my.job_id = j.id
            LEFT JOIN job_runner_python py  ON py.job_id = j.id
            LEFT JOIN job_runner_node   nd  ON nd.job_id = j.id
            WHERE j.enabled = TRUE
              AND j.schedule_cron IS NOT NULL
              AND j.deleted_at IS NULL
            "#
        )
        .fetch_all(&self.pool)
        .await
        .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;

        rows.into_iter()
            .map(|r| {
                let runner_cfg = match r.runner_type.as_str() {
                    "shell" => {
                        let command = r.shell_command.expected_value("shell_command")?;

                        RunnerConfig::Shell {
                            command,
                            working_dir: r.shell_working_dir,
                            timeout_sec: r.shell_timeout_sec.map(|x| x as u32),
                        }
                    }
                    "http" => {
                        let method = r.http_method.expected_value("http_method")?;
                        let url = r.http_url.expected_value("http_url")?;

                        let headers = match r.http_headers {
                            Some(headers_json) => {
                                let v: serde_json::Value = headers_json;
                                match serde_json::from_value(v) {
                                    Ok(map) => Some(map),
                                    Err(e) => {
                                        tracing::error!(
                                            "invalid HTTP headers JSON for job {}: {}",
                                            r.id,
                                            e
                                        );
                                        return Err(ArbiterError::DatabaseError(
                                            "invalid http headers json".to_string(),
                                        ));
                                    }
                                }
                            }
                            None => None,
                        };

                        RunnerConfig::Http {
                            method,
                            url,
                            headers,
                            body: r.http_body,
                            timeout_sec: r.http_timeout_sec.map(|x| x as u32),
                        }
                    }
                    "pgsql" => {
                        let config_id = r.pg_config_id.expected_value("pg_config_id")?;
                        let query = r.pg_query.expected_value("pg_query")?;

                        RunnerConfig::PgSql {
                            config_id,
                            query,
                            timeout_sec: r.pg_timeout_sec.map(|x| x as u32),
                        }
                    }
                    "mysql" => {
                        let config_id = r.my_config_id.expected_value("my_config_id")?;
                        let query = r.my_query.expected_value("my_query")?;

                        RunnerConfig::MySql {
                            config_id,
                            query,
                            timeout_sec: r.my_timeout_sec.map(|x| x as u32),
                        }
                    }
                    "python" => {
                        let module = r.py_module.expected_value("py_module")?;
                        let class_name = r.py_class_name.expected_value("py_class_name")?;

                        RunnerConfig::Python {
                            module,
                            class_name,
                            timeout_sec: r.py_timeout_sec.map(|x| x as u32),
                        }
                    }
                    "node" => {
                        let module = r.node_module.expected_value("node_module")?;
                        let function_name =
                            r.node_function_name.expected_value("node_function_name")?;

                        RunnerConfig::Node {
                            module,
                            function_name,
                            timeout_sec: r.node_timeout_sec.map(|x| x as u32),
                        }
                    }
                    other => {
                        tracing::error!("unknown runner_type '{}' for job {}", other, r.id);
                        return Err(ArbiterError::DatabaseError(format!(
                            "unknown runner_type '{}' for job {}",
                            other, r.id
                        )));
                    }
                };

                let misfire_policy = r.misfire_policy.parse::<MisfirePolicy>().map_err(|e| {
                    tracing::error!(
                        "invalid misfire_policy '{}' on job {}: {}",
                        r.misfire_policy,
                        r.id,
                        e
                    );
                    ArbiterError::InvalidInput(format!("invalid misfire_policy for job {}", r.id))
                })?;

                Ok(JobSpec {
                    id: r.id,
                    name: r.name,
                    schedule_cron: r.schedule_cron,
                    enabled: r.enabled,
                    runner_cfg,
                    max_concurrency: r.max_concurrency as u32,
                    misfire_policy,
                    max_attempts: r.max_attempts as u32,
                    backoff_strategy: r.backoff_strategy.parse()?,
                    backoff_base_secs: r.backoff_base_secs as u32,
                    backoff_cap_secs: r.backoff_cap_secs as u32,
                    prearm_secs: r.prearm_secs as u32,
                })
            })
            .collect()
    }

    async fn insert_job_run_if_missing(
        &self,
        job_id: Uuid,
        scheduled_for: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = self.pool.begin().await?;

        let res = sqlx::query!(
            r#"
            INSERT INTO job_runs (id, job_id, scheduled_for, state)
            VALUES ($1, $2, $3, 'queued')
            ON CONFLICT (job_id, scheduled_for) DO NOTHING
            "#,
            Uuid::new_v4(), // TODO: Do in db maybe?
            job_id,
            scheduled_for,
        )
        .execute(&mut *tx)
        .await?;

        tx.commit().await?;

        let inserted = res.rows_affected() == 1;
        if inserted {
            self.pg_notify_channel("arbiter_runs").await;
        }
        Ok(inserted)
    }

    async fn job_tenant(&self, job_id: Uuid) -> Result<Option<Uuid>> {
        let rec = sqlx::query!("SELECT tenant_id FROM jobs WHERE id = $1", job_id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(rec.map(|r| r.tenant_id))
    }

    async fn await_jobs_change(&self) {
        self.pg_await_channel("arbiter_jobs").await;
    }
}

#[async_trait]
impl RunStore for PgStore {
    async fn prune_runs(&self, older_than: DateTime<Utc>) -> Result<u64> {
        // Drop the pruned runs' log chunks first (they are the runs' output, pruned with the
        // run), then the runs themselves.
        sqlx::query!(
            r#"
            DELETE FROM run_log_chunks
            WHERE run_id IN (
                SELECT id FROM job_runs
                WHERE scheduled_for < $1 AND state IN ('succeeded', 'failed', 'cancelled')
            )
            "#,
            older_than
        )
        .execute(&self.pool)
        .await?;
        // Events are kept as long as runs are. Their deliveries go with them (ON DELETE
        // CASCADE), sent or not: one still pending after the whole retention period has
        // long been given up on.
        sqlx::query!("DELETE FROM events WHERE created_at < $1", older_than)
            .execute(&self.pool)
            .await?;
        let res = sqlx::query!(
            r#"
            DELETE FROM job_runs
            WHERE scheduled_for < $1
              AND state IN ('succeeded', 'failed', 'cancelled')
            "#,
            older_than
        )
        .execute(&self.pool)
        .await?;
        Ok(res.rows_affected())
    }

    async fn await_runs_change(&self) {
        self.pg_await_channel("arbiter_runs").await;
    }

    async fn next_claimable_at(&self) -> Result<Option<DateTime<Utc>>> {
        let rec = sqlx::query!(
            r#"
            SELECT MIN(jr.scheduled_for - j.prearm_secs * interval '1 second') AS next
            FROM job_runs jr
            JOIN jobs j ON j.id = jr.job_id
            WHERE jr.state = 'queued' AND j.enabled = TRUE AND j.deleted_at IS NULL
            "#
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(rec.next)
    }

    async fn claim_job_runs(&self, worker_id: Uuid, limit: u32) -> Result<Vec<JobRun>> {
        let mut tx = self.pool.begin().await?;

        // A run is claimable once it is due, or within its job's lead of being due
        // (prearm_secs). Which of the two decides the state it is given in step 3.
        //
        // Step 1: lock the jobs to claim for. The job row is the lock that makes the
        // per-job limit hold across workers: only the transaction holding it may move one
        // of that job's runs to armed or running, so the count taken in step 2 cannot be overtaken
        // by another claim. Locking the candidate runs instead (the earlier approach) let
        // two workers each lock a different run of the same job and both start theirs.
        // Checking the run's state at the update is not enough either: two claims that
        // read the queue at different moments can see different oldest runs for a job
        // (an older run arrives in between), each under a count of zero.
        //
        // SKIP LOCKED: a job another worker is claiming for is left to that worker rather
        // than waited on. NO KEY UPDATE: the scheduler's run inserts take a key-share lock
        // on the job row through the foreign key, and must not queue behind a claim.
        //
        // The count of runs in progress here only keeps full jobs from using up the limit. It is read
        // from this statement's snapshot, which may predate another worker's commit, so it
        // decides nothing; step 2 counts again once the locks are held.
        let jobs: Vec<Uuid> = sqlx::query_scalar!(
            r#"
            SELECT j.id
            FROM jobs j
            JOIN (
                SELECT jr.job_id, MIN(jr.scheduled_for) AS first_due
                FROM job_runs jr
                JOIN jobs lead ON lead.id = jr.job_id
                WHERE jr.state = 'queued'
                  AND jr.scheduled_for <= now() + lead.prearm_secs * interval '1 second'
                GROUP BY jr.job_id
            ) due ON due.job_id = j.id
            WHERE j.enabled = TRUE
              AND j.deleted_at IS NULL
              AND (SELECT COUNT(*) FROM job_runs r
                   WHERE r.job_id = j.id AND r.state IN ('running', 'armed'))
                  < GREATEST(j.max_concurrency, 1)
            ORDER BY due.first_due
            LIMIT $1
            FOR NO KEY UPDATE OF j SKIP LOCKED
            "#,
            limit as i64
        )
        .fetch_all(&mut *tx)
        .await?;

        if jobs.is_empty() {
            return Ok(Vec::new());
        }

        // Step 2: a new statement, so its snapshot is taken with the job locks held and
        // includes every claim committed before them. Each job offers its oldest due runs
        // up to the room it has left; the oldest of those across jobs are taken. A limit
        // below 1 is read as 1, so that a stray zero cannot park a job for good.
        //
        // No lock on the run rows: PostgreSQL does not allow FOR UPDATE with a window
        // function. The update below checks the state again instead, which covers a run
        // cancelled in between.
        let candidates = sqlx::query!(
            r#"
            SELECT c.id AS "id!", c.job_id AS "job_id!", c.scheduled_for AS "scheduled_for!"
            FROM (
                SELECT jr.id, jr.job_id, jr.scheduled_for,
                       ROW_NUMBER() OVER (
                           PARTITION BY jr.job_id ORDER BY jr.scheduled_for
                       ) AS place
                FROM job_runs jr
                JOIN jobs lead ON lead.id = jr.job_id
                WHERE jr.job_id = ANY($1)
                  AND jr.state = 'queued'
                  AND jr.scheduled_for <= now() + lead.prearm_secs * interval '1 second'
            ) c
            JOIN jobs j ON j.id = c.job_id
            WHERE c.place <= GREATEST(j.max_concurrency, 1)
                  - (SELECT COUNT(*) FROM job_runs r
                     WHERE r.job_id = j.id AND r.state IN ('running', 'armed'))
            ORDER BY c.scheduled_for
            LIMIT $2
            "#,
            &jobs,
            limit as i64
        )
        .fetch_all(&mut *tx)
        .await?;

        let mut runs = Vec::with_capacity(candidates.len());

        for c in candidates {
            // Maybe unneeded, reuse existing?
            let snapshot = self.build_snapshot_for_job(&mut tx, c.job_id).await?;

            let snapshot_json = match serde_json::to_value(&snapshot) {
                Ok(v) => v,
                Err(e) => {
                    tracing::error!("failed to serialize snapshot for job_run {}: {}", c.id, e);
                    return Err(ArbiterError::ExecutionError(
                        "failed to serialize run snapshot".to_string(),
                    ));
                }
            };

            // Step 3: hand the run to the worker with its snapshot. A due run is running
            // from here on. One claimed ahead of its time is armed and has no start time:
            // the worker starts it later (start_armed_run). now() is the start of this
            // transaction throughout, so the two CASEs agree.
            let rec = sqlx::query!(
                r#"
                UPDATE job_runs
                SET state = CASE WHEN scheduled_for <= now() THEN 'running' ELSE 'armed' END,
                    worker_id = $2,
                    started_at = CASE WHEN scheduled_for <= now() THEN now() END,
                    config_snapshot = $3
                WHERE id = $1 AND state = 'queued'
                RETURNING
                    id,
                    job_id,
                    scheduled_for,
                    state,
                    worker_id,
                    attempt,
                    started_at,
                    finished_at,
                    exit_code
                "#,
                c.id,
                worker_id,
                snapshot_json,
            )
            .fetch_optional(&mut *tx)
            .await?;
            // No longer queued: cancelled after step 2 read it. It is not this claim's.
            let Some(rec) = rec else { continue };

            let state = rec.state.parse::<JobRunState>().map_err(|e| {
                tracing::error!(
                    "invalid state '{}' in job_runs for id {}: {}",
                    rec.state,
                    rec.id,
                    e
                );
                ArbiterError::DatabaseError(format!(
                    "invalid state '{}' for run {}",
                    rec.state, rec.id
                ))
            })?;

            runs.push(JobRun {
                id: rec.id,
                job_id: rec.job_id,
                scheduled_for: rec.scheduled_for,
                state,
                worker_id: rec.worker_id,
                exit_code: rec.exit_code,
                attempt: rec.attempt as u32,
                started_at: rec.started_at,
                finished_at: rec.finished_at,
                snapshot: Some(snapshot.clone()),
                result_status: None,
                result: None,
                result_media_type: None,
                error: None,
                error_media_type: None,
            });
        }

        tx.commit().await?;

        // Wake live run/runs streams so the queued -> running transition pushes promptly.
        if !runs.is_empty() {
            self.pg_notify_channel("arbiter_runs").await;
        }
        Ok(runs)
    }

    async fn start_armed_run(&self, run_id: Uuid, worker_id: Uuid) -> Result<bool> {
        // The job is checked again: it may have been disabled since the run was armed,
        // and a run of a disabled job is not started (claims skip them too).
        let res = sqlx::query!(
            r#"
            UPDATE job_runs jr
            SET state = 'running',
                started_at = now()
            FROM jobs j
            WHERE jr.id = $1
              AND jr.worker_id = $2
              AND jr.state = 'armed'
              AND j.id = jr.job_id
              AND j.enabled = TRUE
              AND j.deleted_at IS NULL
            "#,
            run_id,
            worker_id
        )
        .execute(&self.pool)
        .await?;

        let started = res.rows_affected() > 0;
        if started {
            self.pg_notify_channel("arbiter_runs").await;
        }
        Ok(started)
    }

    async fn unarm_run(&self, run_id: Uuid, worker_id: Uuid) -> Result<bool> {
        let requeued = sqlx::query_scalar!(
            r#"
            WITH requeued AS (
                UPDATE job_runs
                SET state = 'queued',
                    worker_id = NULL,
                    started_at = NULL
                WHERE id = $1 AND worker_id = $2 AND state = 'armed'
                RETURNING id, attempt
            ), cleared AS (
                DELETE FROM run_log_chunks c
                USING requeued r
                WHERE c.run_id = r.id AND c.attempt = r.attempt
            )
            SELECT COUNT(*) AS "n!" FROM requeued
            "#,
            run_id,
            worker_id
        )
        .fetch_one(&self.pool)
        .await?;

        if requeued > 0 {
            // Claimable again: wake the workers that may take it.
            self.pg_notify_channel("arbiter_runs").await;
        }
        Ok(requeued > 0)
    }

    async fn finalize_run(
        &self,
        run_id: Uuid,
        new_state: JobRunState,
        outcome: RunOutcome,
    ) -> Result<()> {
        // stdout/stderr are captured live into run_log_chunks during the run, so the outcome's
        // copies are not persisted on the run row.
        let RunOutcome {
            status,
            exit_code,
            result,
            result_media_type,
            error,
            error_media_type,
            ..
        } = outcome;
        let state_str = new_state.to_string();
        let status = status.map(|s| s.to_string());

        // The run's end and the event about it are one transaction: a failed run without
        // its event would be a failure nobody is told about, and an event without the
        // failed run would be a false alarm.
        let mut tx = self.pool.begin().await?;
        sqlx::query!(
            r#"
            UPDATE job_runs
            SET state = $2,
                result_status = $3,
                exit_code = $4,
                result = $5,
                result_media_type = $6,
                error = $7,
                error_media_type = $8,
                finished_at = now()
            WHERE id = $1
            "#,
            run_id,
            state_str,
            status,
            exit_code,
            result,
            result_media_type,
            error,
            error_media_type,
        )
        .execute(&mut *tx)
        .await?;
        let queued = if matches!(new_state, JobRunState::Failed) {
            record_run_failed(&mut tx, run_id).await?
        } else {
            0
        };
        tx.commit().await?;
        if queued > 0 {
            self.pg_notify_channel(DELIVERIES_CHANNEL).await;
        }

        // Wake live run/runs streams so a completion (and stream close) is prompt, not left
        // to the poll backstop.
        self.pg_notify_channel("arbiter_runs").await;
        Ok(())
    }

    async fn reschedule_for_retry(
        &self,
        run_id: Uuid,
        attempt: u32,
        scheduled_for: DateTime<Utc>,
        outcome: RunOutcome,
    ) -> Result<()> {
        // Output for the failed attempt is already in run_log_chunks; not persisted on the row.
        let RunOutcome {
            status,
            exit_code,
            result,
            result_media_type,
            error,
            error_media_type,
            ..
        } = outcome;
        let status = status.map(|s| s.to_string());

        sqlx::query!(
            r#"
            UPDATE job_runs
            SET state = 'queued',
                worker_id = NULL,
                started_at = NULL,
                finished_at = NULL,
                attempt = $2,
                scheduled_for = $3,
                result_status = $4,
                exit_code = $5,
                result = $6,
                result_media_type = $7,
                error = $8,
                error_media_type = $9
            WHERE id = $1
            "#,
            run_id,
            attempt as i32,
            scheduled_for,
            status,
            exit_code,
            result,
            result_media_type,
            error,
            error_media_type,
        )
        .execute(&self.pool)
        .await?;

        // The requeued run is claimable again (at its backoff time); wake workers.
        self.pg_notify_channel("arbiter_runs").await;
        Ok(())
    }
}

#[async_trait]
impl WorkerStore for PgStore {
    async fn heartbeat(&self, worker: &WorkerRecord) -> Result<()> {
        sqlx::query!(
            r#"
            INSERT INTO workers(id, display_name, hostname, last_seen, capacity, version, active)
            VALUES ($1, $2, $3, $4, $5, $6, true)
            ON CONFLICT (id) DO UPDATE
            SET last_seen = EXCLUDED.last_seen,
                hostname = EXCLUDED.hostname,
                capacity = EXCLUDED.capacity,
                version = EXCLUDED.version,
                active = true
        "#,
            worker.id,
            worker.display_name,
            worker.hostname,
            worker.last_seen,
            worker.capacity as i64,
            worker.version,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn incr_restart_count(&self, id: Uuid, version: &str) -> Result<u32> {
        let rec = sqlx::query!(
            r#"
        UPDATE workers
        SET restart_count = restart_count + 1,
            active = true,
            version = $2
        WHERE id = $1
        RETURNING restart_count
        "#,
            id,
            version,
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(rec.restart_count as u32)
    }

    async fn insert_worker(
        &self,
        id: Uuid,
        display_name: &str,
        hostname: &str,
        version: &str,
        restart_count: u32,
    ) -> Result<()> {
        sqlx::query!(
            r#"
        INSERT INTO workers(id, display_name, hostname, last_seen, capacity, restart_count, version)
        VALUES ($1, $2, $3, NOW(), 4, $4, $5)
        "#,
            id,
            display_name,
            hostname,
            restart_count as i32,
            version
        )
        .execute(&self.pool)
        .await?;
        self.pg_notify_channel("arbiter_workers").await;
        Ok(())
    }

    async fn await_workers_change(&self) {
        self.pg_await_channel("arbiter_workers").await;
    }

    async fn lookup_by_id(&self, id: Uuid) -> Result<Option<(String, u32)>> {
        let rec = sqlx::query!(
            "SELECT display_name, restart_count FROM workers WHERE id=$1",
            id
        )
        .fetch_optional(&self.pool)
        .await?;

        Ok(rec.map(|r| (r.display_name, r.restart_count as u32)))
    }

    async fn reclaim_dead_workers_jobs(&self, dead_after_secs: u32) -> Result<u64> {
        // One statement: the runs go back to the queue and lose the output of the
        // attempt that was cut short together, or not at all.
        let requeued = sqlx::query_scalar!(
            r#"
            WITH requeued AS (
                UPDATE job_runs
                SET state = 'queued',
                    worker_id = NULL,
                    started_at = NULL
                WHERE state IN ('running', 'armed')
                  AND worker_id IN (
                    SELECT id FROM workers
                    WHERE last_seen < now() - ($1::bigint || ' seconds')::interval
                  )
                RETURNING id, attempt
            ), cleared AS (
                DELETE FROM run_log_chunks c
                USING requeued r
                WHERE c.run_id = r.id AND c.attempt = r.attempt
            )
            SELECT COUNT(*) AS "n!" FROM requeued
            "#,
            dead_after_secs as i64
        )
        .fetch_one(&self.pool)
        .await?;

        if requeued > 0 {
            self.pg_notify_channel("arbiter_workers").await;
            // A reclaim requeues those runs, so wake run listeners too.
            self.pg_notify_channel("arbiter_runs").await;
        }
        Ok(requeued as u64)
    }

    async fn release_worker_runs(&self, worker_id: Uuid) -> Result<u64> {
        let requeued = sqlx::query_scalar!(
            r#"
            WITH requeued AS (
                UPDATE job_runs
                SET state = 'queued',
                    worker_id = NULL,
                    started_at = NULL
                WHERE state IN ('running', 'armed') AND worker_id = $1
                RETURNING id, attempt
            ), cleared AS (
                DELETE FROM run_log_chunks c
                USING requeued r
                WHERE c.run_id = r.id AND c.attempt = r.attempt
            )
            SELECT COUNT(*) AS "n!" FROM requeued
            "#,
            worker_id
        )
        .fetch_one(&self.pool)
        .await?;

        if requeued > 0 {
            // The runs are claimable again: wake the workers that will take them.
            self.pg_notify_channel("arbiter_runs").await;
        }
        Ok(requeued as u64)
    }

    async fn am_i_leader(&self) -> Result<bool> {
        // Lease-row election: stable per node (unlike a pooled advisory lock, which is
        // session-scoped and can flip with connection routing) and TTL-based failover.
        let now = Utc::now();
        let expires = now + Duration::seconds(10);
        let res = sqlx::query!(
            r#"
            INSERT INTO leader_lease (id, holder, expires_at)
            VALUES (1, $1, $2)
            ON CONFLICT (id) DO UPDATE
            SET holder = EXCLUDED.holder, expires_at = EXCLUDED.expires_at
            WHERE leader_lease.holder = $1 OR leader_lease.expires_at <= $3
            "#,
            self.node_id,
            expires,
            now
        )
        .execute(&self.pool)
        .await?;
        if res.rows_affected() > 0 {
            return Ok(true);
        }
        let holder = sqlx::query_scalar!(r#"SELECT holder FROM leader_lease WHERE id = 1"#)
            .fetch_optional(&self.pool)
            .await?
            .flatten();
        Ok(holder == Some(self.node_id))
    }
}

#[async_trait]
impl ApiStore for PgStore {
    async fn health_check(&self) -> Result<()> {
        sqlx::query!("SELECT 1::int AS health_check")
            .fetch_one(&self.pool)
            .await
            .map_err(|e| ArbiterError::DatabaseError(e.to_string()))?;
        Ok(())
    }

    async fn get_job(&self, job_id: Uuid, scope: Option<Uuid>) -> Result<JobSpec> {
        self.load_jobspec_full(job_id, scope).await
    }

    async fn create_job(
        &self,
        tenant_id: Uuid,
        name: &str,
        schedule_cron: Option<String>,
        runner_cfg: RunnerConfig,
        max_concurrency: u32,
        misfire_policy: MisfirePolicy,
        retry: RetryConfig,
    ) -> Result<JobSpec> {
        let mut tx = self.pool.begin().await?;

        let runner_type = runner_cfg.type_of_str();
        let new_id = Uuid::new_v4();

        sqlx::query!(
            r#"
        INSERT INTO jobs (
            id, tenant_id, name, schedule_cron,
            runner_type, max_concurrency, misfire_policy,
            max_attempts, backoff_strategy, backoff_base_secs, backoff_cap_secs
        )
        VALUES ($1, $2, $3, $4, $5, $6, $7, $8, $9, $10, $11)
        "#,
            new_id,
            tenant_id,
            name,
            schedule_cron,
            runner_type,
            max_concurrency as i32,
            misfire_policy.to_string(),
            retry.max_attempts as i32,
            retry.backoff_strategy.to_string(),
            retry.backoff_base_secs as i32,
            retry.backoff_cap_secs as i32,
        )
        .execute(&mut *tx)
        .await?;

        match &runner_cfg {
            RunnerConfig::Shell {
                command,
                working_dir,
                timeout_sec,
            } => {
                sqlx::query!(
                    r#"
                INSERT INTO job_runner_shell (job_id, command, working_dir, timeout_sec)
                VALUES ($1, $2, $3, $4)
                "#,
                    new_id,
                    command,
                    working_dir.as_deref(),
                    timeout_sec.map(|x| x as i32)
                )
                .execute(&mut *tx)
                .await?;
            }

            RunnerConfig::Http {
                method,
                url,
                headers,
                body,
                timeout_sec,
            } => {
                sqlx::query!(
                    r#"
                INSERT INTO job_runner_http (
                    job_id, method, url, headers, body, timeout_sec
                )
                VALUES ($1, $2, $3, $4, $5, $6)
                "#,
                    new_id,
                    method,
                    url,
                    headers.as_ref().map(|h| serde_json::json!(h)),
                    body.as_deref(),
                    timeout_sec.map(|x| x as i32),
                )
                .execute(&mut *tx)
                .await?;
            }

            RunnerConfig::PgSql {
                config_id,
                query,
                timeout_sec,
            } => {
                sqlx::query!(
                    r#"
                INSERT INTO job_runner_pgsql (
                    job_id, config_id, query, timeout_sec
                )
                VALUES ($1, $2, $3, $4)
                "#,
                    new_id,
                    config_id,
                    query,
                    timeout_sec.map(|x| x as i32)
                )
                .execute(&mut *tx)
                .await?;
            }

            RunnerConfig::MySql {
                config_id,
                query,
                timeout_sec,
            } => {
                sqlx::query!(
                    r#"
                INSERT INTO job_runner_mysql (
                    job_id, config_id, query, timeout_sec
                )
                VALUES ($1, $2, $3, $4)
                "#,
                    new_id,
                    config_id,
                    query,
                    timeout_sec.map(|x| x as i32)
                )
                .execute(&mut *tx)
                .await?;
            }

            RunnerConfig::Python {
                module,
                class_name,
                timeout_sec,
            } => {
                sqlx::query!(
                    r#"
                INSERT INTO job_runner_python (
                    job_id, module, class_name, timeout_sec
                )
                VALUES ($1, $2, $3, $4)
                "#,
                    new_id,
                    module,
                    class_name,
                    timeout_sec.map(|x| x as i32)
                )
                .execute(&mut *tx)
                .await?;
            }

            RunnerConfig::Node {
                module,
                function_name,
                timeout_sec,
            } => {
                sqlx::query!(
                    r#"
                INSERT INTO job_runner_node (
                    job_id, module, function_name, timeout_sec
                )
                VALUES ($1, $2, $3, $4)
                "#,
                    new_id,
                    module,
                    function_name,
                    timeout_sec.map(|x| x as i32)
                )
                .execute(&mut *tx)
                .await?;
            }
        }

        tx.commit().await?;

        self.pg_notify_channel("arbiter_jobs").await;
        self.load_jobspec_full(new_id, None).await
    }

    async fn list_jobs(&self, scope: Option<Uuid>) -> Result<Vec<JobSpec>> {
        let ids = sqlx::query!(
            r#"
            SELECT id, name, schedule_cron, enabled, max_concurrency, misfire_policy
            FROM jobs
            WHERE deleted_at IS NULL
              AND ($1::uuid IS NULL OR tenant_id = $1)
            ORDER BY created_at DESC
            "#,
            scope
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::new();
        // TODO: make single query?
        for row in ids {
            out.push(self.load_jobspec_full(row.id, None).await?);
        }
        Ok(out)
    }

    //TODO: filter based on updated at?
    async fn list_recent_runs(
        &self,
        limit: Option<u32>,
        before: Option<DateTime<Utc>>,
        after: Option<DateTime<Utc>>,
        by_job_id: Option<Uuid>,
        by_worker_id: Option<Uuid>,
        scope: Option<Uuid>,
    ) -> Result<Vec<JobRun>> {
        let filter = RunFilter { before, after, by_job_id, by_worker_id, state: None, scope };
        self.list_runs(&filter, limit).await
    }

    async fn list_runs(&self, filter: &RunFilter, limit: Option<u32>) -> Result<Vec<JobRun>> {
        let rows = sqlx::query!(
            r#"
            SELECT
                id,
                job_id,
                scheduled_for,
                state,
                worker_id,
                attempt,
                queued_at,
                started_at,
                finished_at,
                exit_code,
                config_snapshot,
                result_status,
                result,
                result_media_type,
                error,
                error_media_type
            FROM job_runs
            WHERE ($1::timestamptz IS NULL OR scheduled_for < $1)
              AND ($2::timestamptz IS NULL OR scheduled_for > $2)
              AND ($4::uuid IS NULL OR job_id = $4)
              AND ($5::uuid IS NULL OR worker_id = $5)
              AND ($6::uuid IS NULL OR job_id IN (SELECT id FROM jobs WHERE tenant_id = $6))
              AND ($7::text IS NULL OR state = $7)
            ORDER BY scheduled_for DESC
            LIMIT COALESCE($3::BIGINT, 9223372036854775807)
            "#,
            filter.before,
            filter.after,
            limit.map(i64::from),
            filter.by_job_id,
            filter.by_worker_id,
            filter.scope,
            filter.state.map(|s| s.to_string()),
        )
        .fetch_all(&self.pool)
        .await?;

        let mut out = Vec::with_capacity(rows.len());

        for r in rows {
            let state = r.state.parse::<JobRunState>().map_err(|e| {
                tracing::error!(
                    "invalid state '{}' in job_runs for id {}: {}",
                    r.state,
                    r.id,
                    e
                );
                ArbiterError::DatabaseError(format!("invalid state '{}' for run {}", r.state, r.id))
            })?;

            let snapshot = match r.config_snapshot {
                Some(config_snapshot) => {
                    match serde_json::from_value::<ExecutableConfigSnapshot>(config_snapshot) {
                        Ok(snap) => Some(snap),
                        Err(e) => {
                            tracing::error!(
                                "Error deserializing jon run snapshot, for run {} : {}",
                                r.id,
                                e
                            );
                            continue;
                        }
                    }
                }
                None => None,
            };

            let result_status = match r.result_status {
                Some(s) => Some(s.parse::<ResultStatus>()?),
                None => None,
            };

            out.push(JobRun {
                id: r.id,
                job_id: r.job_id,
                scheduled_for: r.scheduled_for,
                state,
                worker_id: r.worker_id,
                exit_code: r.exit_code,
                attempt: r.attempt as u32,
                started_at: r.started_at,
                finished_at: r.finished_at,
                snapshot,
                result_status,
                result: r.result,
                result_media_type: r.result_media_type,
                error: r.error,
                error_media_type: r.error_media_type,
            });
        }

        Ok(out)
    }

    async fn count_runs(&self, filter: &RunFilter) -> Result<RunCounts> {
        let rows = sqlx::query!(
            r#"
            SELECT state, COUNT(*) AS "count!"
            FROM job_runs
            WHERE ($1::timestamptz IS NULL OR scheduled_for < $1)
              AND ($2::timestamptz IS NULL OR scheduled_for > $2)
              AND ($3::uuid IS NULL OR job_id = $3)
              AND ($4::uuid IS NULL OR worker_id = $4)
              AND ($5::uuid IS NULL OR job_id IN (SELECT id FROM jobs WHERE tenant_id = $5))
            GROUP BY state
            "#,
            filter.before,
            filter.after,
            filter.by_job_id,
            filter.by_worker_id,
            filter.scope,
        )
        .fetch_all(&self.pool)
        .await?;

        let mut counts = RunCounts::default();
        for row in rows {
            let state = row.state.parse::<JobRunState>()?;
            counts.set(state, u32::try_from(row.count).unwrap_or(u32::MAX));
        }
        Ok(counts)
    }

    async fn get_run(&self, run_id: Uuid, scope: Option<Uuid>) -> Result<Option<JobRun>> {
        let r = sqlx::query!(
            r#"
            SELECT
                id, job_id, scheduled_for, state, worker_id, attempt, started_at,
                finished_at, exit_code, config_snapshot, result_status,
                result, result_media_type, error, error_media_type
            FROM job_runs
            WHERE id = $1
              AND ($2::uuid IS NULL OR job_id IN (SELECT id FROM jobs WHERE tenant_id = $2))
            "#,
            run_id,
            scope,
        )
        .fetch_optional(&self.pool)
        .await?;

        let Some(r) = r else { return Ok(None) };
        let state = r.state.parse::<JobRunState>().map_err(|e| {
            ArbiterError::DatabaseError(format!("invalid state '{}' for run {}: {e}", r.state, r.id))
        })?;
        let snapshot = match r.config_snapshot {
            Some(v) => serde_json::from_value::<ExecutableConfigSnapshot>(v).ok(),
            None => None,
        };
        let result_status = match r.result_status {
            Some(s) => Some(s.parse::<ResultStatus>()?),
            None => None,
        };
        Ok(Some(JobRun {
            id: r.id,
            job_id: r.job_id,
            scheduled_for: r.scheduled_for,
            state,
            worker_id: r.worker_id,
            exit_code: r.exit_code,
            attempt: r.attempt as u32,
            started_at: r.started_at,
            finished_at: r.finished_at,
            snapshot,
            result_status,
            result: r.result,
            result_media_type: r.result_media_type,
            error: r.error,
            error_media_type: r.error_media_type,
        }))
    }

    async fn set_job_enabled(&self, job_id: Uuid, enabled: bool) -> Result<()> {
        if !enabled {
            self.invalidate_queued_runs(job_id).await?;
        }
        sqlx::query!(
            r#"
            UPDATE jobs
            SET enabled = $2
            WHERE id = $1
                AND deleted_at IS NULL
            "#,
            job_id,
            enabled
        )
        .execute(&self.pool)
        .await?;

        self.pg_notify_channel("arbiter_jobs").await;
        Ok(())
    }

    async fn enable_job(&self, job_id: Uuid) -> Result<()> {
        self.set_job_enabled(job_id, true).await
    }

    async fn disable_job(&self, job_id: Uuid) -> Result<()> {
        self.set_job_enabled(job_id, false).await
    }

    // TODO: when certain fields change(schedule, command, runner, etc). Delete and replan all upcoming runs
    async fn update_job(
        &self,
        job_id: Uuid,
        name: Option<String>,
        schedule_cron: Option<Option<String>>,
        runner_cfg: Option<RunnerConfig>,
        max_concurrency: Option<u32>,
        misfire_policy: Option<MisfirePolicy>,
        retry: Option<RetryConfig>,
    ) -> Result<JobSpec> {
        let mut tx = self.pool.begin().await?;

        let schedule_specified = schedule_cron.is_some();
        let misfire_policy_specified = misfire_policy.is_some();
        let runner_cfg_specified = runner_cfg.is_some();
        let invalidate = schedule_specified
            || misfire_policy_specified
            || runner_cfg_specified;
        let schedule_val = schedule_cron.unwrap_or(None);

        // Update core job metadata
        let updated = sqlx::query!(
            r#"
            UPDATE jobs
            SET
                name = COALESCE($2, name),
                schedule_cron = CASE
                    WHEN $6 = FALSE THEN schedule_cron
                    ELSE $3::text
                END,
                max_concurrency = COALESCE($4, max_concurrency),
                misfire_policy = COALESCE($5, misfire_policy),
                max_attempts = COALESCE($7, max_attempts),
                backoff_strategy = COALESCE($8, backoff_strategy),
                backoff_base_secs = COALESCE($9, backoff_base_secs),
                backoff_cap_secs = COALESCE($10, backoff_cap_secs)
            WHERE id = $1 AND deleted_at IS NULL
            RETURNING runner_type
            "#,
            job_id,
            name,
            schedule_val,
            max_concurrency.map(|x| x as i32),
            misfire_policy.map(|x| x.to_string()),
            schedule_specified,
            retry.map(|r| r.max_attempts as i32),
            retry.map(|r| r.backoff_strategy.to_string()),
            retry.map(|r| r.backoff_base_secs as i32),
            retry.map(|r| r.backoff_cap_secs as i32),
        )
        .fetch_optional(&mut *tx)
        .await?;

        let Some(old) = updated else {
            return Err(ArbiterError::NotFound(format!("job {} not found", job_id)));
        };

        // If runner config replaced
        if let Some(new_cfg) = runner_cfg {

            // Remove old runner row
            match old.runner_type.as_str() {
                "shell" => {
                    sqlx::query!("DELETE FROM job_runner_shell WHERE job_id=$1", job_id)
                        .execute(&mut *tx)
                        .await?;
                }
                "http" => {
                    sqlx::query!("DELETE FROM job_runner_http WHERE job_id=$1", job_id)
                        .execute(&mut *tx)
                        .await?;
                }
                "pgsql" => {
                    sqlx::query!("DELETE FROM job_runner_pgsql WHERE job_id=$1", job_id)
                        .execute(&mut *tx)
                        .await?;
                }
                "mysql" => {
                    sqlx::query!("DELETE FROM job_runner_mysql WHERE job_id=$1", job_id)
                        .execute(&mut *tx)
                        .await?;
                }
                "python" => {
                    sqlx::query!("DELETE FROM job_runner_python WHERE job_id=$1", job_id)
                        .execute(&mut *tx)
                        .await?;
                }
                "node" => {
                    sqlx::query!("DELETE FROM job_runner_node WHERE job_id=$1", job_id)
                        .execute(&mut *tx)
                        .await?;
                }
                _ => {
                    return Err(ArbiterError::DatabaseError(format!(
                        "unknown runner_type '{}' for job {}",
                        old.runner_type, job_id
                    )));
                }
            }

            // Insert new config row
            let cfg = new_cfg; // shadow for match
            let new_type = cfg.type_of_str();

            sqlx::query!(
                "UPDATE jobs SET runner_type=$2 WHERE id=$1",
                job_id,
                new_type
            )
            .execute(&mut *tx)
            .await?;

            // Use create_job match arms as template
            match cfg {
                RunnerConfig::Shell {
                    command,
                    working_dir,
                    timeout_sec,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO job_runner_shell(job_id,command,working_dir,timeout_sec)
                       VALUES ($1,$2,$3,$4)"#,
                        job_id,
                        command,
                        working_dir,
                        timeout_sec.map(|x| x as i32)
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                RunnerConfig::Http {
                    method,
                    url,
                    headers,
                    body,
                    timeout_sec,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO job_runner_http(job_id,method,url,headers,body,timeout_sec)
                       VALUES ($1,$2,$3,$4,$5,$6)"#,
                        job_id,
                        method,
                        url,
                        headers.as_ref().map(|h| serde_json::json!(h)),
                        body,
                        timeout_sec.map(|x| x as i32)
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                RunnerConfig::PgSql {
                    config_id,
                    query,
                    timeout_sec,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO job_runner_pgsql(job_id,config_id,query,timeout_sec)
                       VALUES ($1,$2,$3,$4)"#,
                        job_id,
                        config_id,
                        query,
                        timeout_sec.map(|x| x as i32)
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                RunnerConfig::MySql {
                    config_id,
                    query,
                    timeout_sec,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO job_runner_mysql(job_id,config_id,query,timeout_sec)
                       VALUES ($1,$2,$3,$4)"#,
                        job_id,
                        config_id,
                        query,
                        timeout_sec.map(|x| x as i32)
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                RunnerConfig::Python {
                    module,
                    class_name,
                    timeout_sec,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO job_runner_python(job_id,module,class_name,timeout_sec)
                       VALUES ($1,$2,$3,$4)"#,
                        job_id,
                        module,
                        class_name,
                        timeout_sec.map(|x| x as i32)
                    )
                    .execute(&mut *tx)
                    .await?;
                }
                RunnerConfig::Node {
                    module,
                    function_name,
                    timeout_sec,
                } => {
                    sqlx::query!(
                        r#"INSERT INTO job_runner_node(job_id,module,function_name,timeout_sec)
                       VALUES ($1,$2,$3,$4)"#,
                        job_id,
                        module,
                        function_name,
                        timeout_sec.map(|x| x as i32)
                    )
                    .execute(&mut *tx)
                    .await?;
                }
            }
        }

        if invalidate {
            self.invalidate_queued_runs(job_id).await?;
        }

        tx.commit().await?;

        self.load_jobspec_full(job_id, None).await
    }

    async fn set_job_prearm(&self, job_id: Uuid, prearm_secs: u32) -> Result<()> {
        if prearm_secs > MAX_PREARM_SECS {
            return Err(ArbiterError::ValidationError(format!(
                "a run can be claimed at most {MAX_PREARM_SECS} seconds ahead"
            )));
        }
        let res = sqlx::query!(
            "UPDATE jobs SET prearm_secs = $2 WHERE id = $1 AND deleted_at IS NULL",
            job_id,
            prearm_secs as i32
        )
        .execute(&self.pool)
        .await?;
        if res.rows_affected() == 0 {
            return Err(ArbiterError::NotFound(format!("job {} not found", job_id)));
        }
        self.pg_notify_channel("arbiter_jobs").await;
        // The lead decides when the job's queued runs become claimable.
        self.pg_notify_channel("arbiter_runs").await;
        Ok(())
    }

    async fn delete_job(&self, job_id: Uuid) -> Result<()> {
        self.invalidate_queued_runs(job_id).await?;

        sqlx::query!(
            r#"
            UPDATE jobs
            SET deleted_at = now()
            WHERE id = $1
            "#,
            job_id
        )
        .execute(&self.pool)
        .await?;

        self.pg_notify_channel("arbiter_jobs").await;
        Ok(())
    }

    async fn create_adhoc_run(&self, job_id: Uuid) -> Result<JobRun> {
        let mut tx = self.pool.begin().await?;

        // Validate job exists + resolve config
        let snapshot = self.build_snapshot_for_job(&mut tx, job_id).await?;

        let snapshot_json = serde_json::to_value(&snapshot)
            .map_err(|e| ArbiterError::ExecutionError(e.to_string()))?;

        let id = Uuid::new_v4();

        let rec = sqlx::query!(
            r#"
        INSERT INTO job_runs(id, job_id, scheduled_for, state, config_snapshot)
        VALUES ($1, $2, now(), 'queued', $3)
        RETURNING id, job_id, scheduled_for, state, worker_id, attempt,
                  started_at, finished_at, exit_code
        "#,
            id,
            job_id,
            snapshot_json,
        )
        .fetch_one(&mut *tx)
        .await?;

        tx.commit().await?;

        self.pg_notify_channel("arbiter_runs").await;
        Ok(JobRun {
            id: rec.id,
            job_id: rec.job_id,
            scheduled_for: rec.scheduled_for,
            state: rec.state.parse()?,
            worker_id: rec.worker_id,
            exit_code: rec.exit_code,
            attempt: rec.attempt as u32,
            started_at: rec.started_at,
            finished_at: rec.finished_at,
            snapshot: Some(snapshot),
            result_status: None,
            result: None,
            result_media_type: None,
            error: None,
            error_media_type: None,
        })
    }

    async fn cancel_run(&self, run_id: Uuid) -> Result<()> {
        let res = sqlx::query!(
            r#"
            UPDATE job_runs
            SET state = 'cancelled',
                exit_code = NULL
            WHERE id = $1
              AND state IN ('queued', 'armed')
            "#,
            run_id
        )
        .execute(&self.pool)
        .await?;

        if res.rows_affected() == 0 {
            return Err(ArbiterError::ValidationError(format!(
                "Run {} has already started or does not exist",
                run_id
            )));
        }

        Ok(())
    }

    async fn set_job_env(&self, job_id: Uuid, env: HashMap<String, String>) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        sqlx::query!("DELETE FROM job_env_vars WHERE job_id = $1", job_id)
            .execute(&mut *tx)
            .await?;
        for (key, value) in &env {
            sqlx::query!(
                "INSERT INTO job_env_vars (job_id, key, value) VALUES ($1, $2, $3)",
                job_id,
                key,
                value
            )
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn get_job_env(&self, job_id: Uuid) -> Result<HashMap<String, String>> {
        let rows = sqlx::query!(
            "SELECT key, value FROM job_env_vars WHERE job_id = $1",
            job_id
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows.into_iter().map(|r| (r.key, r.value)).collect())
    }

    async fn list_workers(&self) -> Result<Vec<WorkerRecord>> {
        let rows = sqlx::query!(
            r#"
            SELECT id, display_name, hostname, last_seen, capacity, restart_count, version
            FROM workers
            ORDER BY last_seen DESC
            "#
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| WorkerRecord {
                id: r.id,
                display_name: r.display_name,
                hostname: r.hostname,
                last_seen: r.last_seen,
                capacity: r.capacity as u32,
                restart_count: r.restart_count as u32,
                version: r.version,
            })
            .collect())
    }

    async fn get_user_by_id(&self, user_id: Uuid) -> Result<User> {
        let rec = sqlx::query!(
            r#"
        SELECT id, username, password_hash, role, tenant_id, created_at
        FROM users
        WHERE id = $1
        "#,
            user_id,
        )
        .fetch_optional(&self.pool)
        .await?;

        let rec = match rec {
            Some(r) => r,
            None => {
                return Err(ArbiterError::NotFound(format!(
                    "User with id {} not found",
                    user_id
                )));
            }
        };

        Ok(User {
            id: rec.id,
            username: rec.username,
            password_hash: rec.password_hash,
            role: rec.role.parse()?,
            tenant_id: rec.tenant_id,
            created_at: rec.created_at,
        })
    }

    async fn get_user_by_username(&self, username: &str) -> Result<User> {
        let rec = sqlx::query!(
            r#"
        SELECT id, username, password_hash, role, tenant_id, created_at
        FROM users
        WHERE username = $1
        "#,
            username,
        )
        .fetch_optional(&self.pool)
        .await?;

        let rec = match rec {
            Some(r) => r,
            None => {
                return Err(ArbiterError::NotFound(format!(
                    "User with username {} not found",
                    username
                )));
            }
        };

        Ok(User {
            id: rec.id,
            username: rec.username,
            password_hash: rec.password_hash,
            role: rec.role.parse()?,
            tenant_id: rec.tenant_id,
            created_at: rec.created_at,
        })
    }

    async fn create_user(
        &self,
        username: &str,
        password_hash: &str,
        role: UserRole,
        tenant_id: Option<Uuid>,
    ) -> Result<User> {
        let rec = sqlx::query!(
            r#"
        INSERT INTO users (username, password_hash, role, tenant_id)
        VALUES ($1, $2, $3, $4)
        RETURNING id, username, password_hash, role, tenant_id, created_at
        "#,
            username,
            password_hash,
            role.to_string(),
            tenant_id,
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(User {
            id: rec.id,
            username: rec.username,
            password_hash: rec.password_hash,
            role: rec.role.parse()?,
            tenant_id: rec.tenant_id,
            created_at: rec.created_at,
        })
    }

    async fn list_users(&self) -> Result<Vec<User>> {
        let rows = sqlx::query!(
            r#"
        SELECT id, username, password_hash, role, tenant_id, created_at
        FROM users
        ORDER BY created_at DESC
        "#
        )
        .fetch_all(&self.pool)
        .await?;

        Ok(rows
            .into_iter()
            .map(|r| User {
                id: r.id,
                username: r.username,
                password_hash: r.password_hash,
                role: r.role.parse().unwrap(),
                tenant_id: r.tenant_id,
                created_at: r.created_at,
            })
            .collect())
    }

    async fn delete_user(&self, user_id: Uuid) -> Result<()> {
        sqlx::query!(
            r#"
        DELETE FROM users
        WHERE id = $1
        "#,
            user_id,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn update_password(&self, user_id: Uuid, password_hash: &str) -> Result<()> {
        sqlx::query!(
            r#"
        UPDATE users
        SET password_hash = $2
        WHERE id = $1
        "#,
            user_id,
            password_hash,
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    async fn update_user(
        &self,
        user_id: Uuid,
        username: Option<&str>,
        password_hash: Option<&str>,
        role: Option<UserRole>,
    ) -> Result<User> {
        let rec = sqlx::query!(
            r#"
        UPDATE users
        SET password_hash = COALESCE($2, password_hash),
            username = COALESCE($3, username),
            role = COALESCE($4, role)
        WHERE id = $1
        RETURNING password_hash, username, role, id, tenant_id, created_at
        "#,
            user_id,
            password_hash,
            username,
            role.map(|r| r.to_string())
        )
        .fetch_one(&self.pool)
        .await?;

        Ok(User {
            id: rec.id,
            username: rec.username,
            created_at: rec.created_at,
            password_hash: rec.password_hash,
            role: rec.role.parse()?,
            tenant_id: rec.tenant_id,
        })
    }

    async fn count_users(&self) -> Result<u32> {
        let rec = sqlx::query!(
            r#"
        SELECT COUNT(*)::bigint AS count
        FROM users
        "#
        )
        .fetch_one(&self.pool)
        .await?;

        let rec_count = rec.count.unwrap_or(0);
        let count: u32 = if let Ok(cnt) = rec_count.try_into() {
            cnt
        } else {
            return Err(ArbiterError::DatabaseError(format!(
                "Too many users {rec_count}"
            )));
        };

        Ok(count)
    }
}

#[async_trait]
impl NodeStore for PgStore {
    async fn report_node(&self, node: &NodeInfo) -> Result<()> {
        let newest = migrate::Plan::built_in().newest();
        migrate::put_node(&self.pool, node, newest, None).await?;
        Ok(())
    }

    async fn mark_node_stopped(&self, id: Uuid) -> Result<()> {
        sqlx::query("UPDATE nodes SET stopped_at = now(), waiting_migration = NULL WHERE id = $1")
            .bind(id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn list_nodes(&self) -> Result<Vec<NodeRecord>> {
        type Row = (
            Uuid,
            String,
            String,
            String,
            String,
            i64,
            DateTime<Utc>,
            DateTime<Utc>,
            Option<DateTime<Utc>>,
            Option<i64>,
            bool,
        );
        let rows: Vec<Row> = sqlx::query_as(
            r#"
            SELECT id, display_name, hostname, roles, build, schema_version, started_at,
                   last_seen, stopped_at, waiting_migration,
                   (stopped_at IS NULL AND last_seen > now() - $1 * interval '1 second')
            FROM nodes
            ORDER BY last_seen DESC, display_name
            "#,
        )
        .bind(NODE_LIVE_SECS as i32)
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| NodeRecord {
                id: r.0,
                display_name: r.1,
                hostname: r.2,
                roles: r.3,
                build: r.4,
                schema_version: r.5 as u32,
                started_at: r.6,
                last_seen: r.7,
                stopped_at: r.8,
                waiting_migration: r.9.map(|v| v as u32),
                live: r.10,
            })
            .collect())
    }
}

#[async_trait]
impl SettingsStore for PgStore {
    async fn get_setting(&self, key: &str) -> Result<Option<String>> {
        let row = sqlx::query!("SELECT value FROM settings WHERE key = $1", key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|r| r.value))
    }

    async fn set_setting(&self, key: &str, value: &str) -> Result<()> {
        sqlx::query!(
            r#"
            INSERT INTO settings (key, value, updated_at)
            VALUES ($1, $2, now())
            ON CONFLICT (key) DO UPDATE SET value = EXCLUDED.value, updated_at = now()
            "#,
            key,
            value
        )
        .execute(&self.pool)
        .await?;
        // Wake any listeners (best-effort; the backstop poll covers a missed notify).
        self.pg_notify_channel("arbiter_settings").await;
        Ok(())
    }

    async fn list_settings(&self) -> Result<Vec<Setting>> {
        let rows = sqlx::query!("SELECT key, value FROM settings ORDER BY key")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| Setting {
                key: r.key,
                value: r.value,
            })
            .collect())
    }

    async fn await_settings_change(&self) {
        self.pg_await_channel("arbiter_settings").await;
    }
}

#[async_trait]
impl SecretStore for PgStore {
    async fn upsert_secret(
        &self,
        tenant_id: Uuid,
        name: &str,
        value_ct: &[u8],
        value_nonce: &[u8],
        aead_algo: &str,
        dek_wrapped: &[u8],
        kek_version: u32,
    ) -> Result<Uuid> {
        let rec = sqlx::query!(
            r#"
            INSERT INTO secrets (tenant_id, name, value_ct, value_nonce, aead_algo, dek_wrapped, kek_version)
            VALUES ($1, $2, $3, $4, $5, $6, $7)
            ON CONFLICT (tenant_id, name) DO UPDATE SET
                value_ct = $3, value_nonce = $4, aead_algo = $5,
                dek_wrapped = $6, kek_version = $7, updated_at = now()
            RETURNING id
            "#,
            tenant_id,
            name,
            value_ct,
            value_nonce,
            aead_algo,
            dek_wrapped,
            kek_version as i32,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(rec.id)
    }

    async fn get_secret_by_name(&self, tenant: Uuid, name: &str) -> Result<Option<StoredSecret>> {
        let rec = sqlx::query!(
            r#"SELECT id, name, value_ct, value_nonce, aead_algo, dek_wrapped, kek_version,
                      created_at, updated_at
               FROM secrets WHERE tenant_id = $1 AND name = $2"#,
            tenant,
            name
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(rec.map(|r| StoredSecret {
            id: r.id,
            name: r.name,
            value_ct: r.value_ct,
            value_nonce: r.value_nonce,
            aead_algo: r.aead_algo,
            dek_wrapped: r.dek_wrapped,
            kek_version: r.kek_version as u32,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }))
    }

    async fn get_secret(&self, id: Uuid, scope: Option<Uuid>) -> Result<Option<StoredSecret>> {
        let rec = sqlx::query!(
            r#"SELECT id, name, value_ct, value_nonce, aead_algo, dek_wrapped, kek_version,
                      created_at, updated_at
               FROM secrets WHERE id = $1 AND ($2::uuid IS NULL OR tenant_id = $2)"#,
            id,
            scope
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(rec.map(|r| StoredSecret {
            id: r.id,
            name: r.name,
            value_ct: r.value_ct,
            value_nonce: r.value_nonce,
            aead_algo: r.aead_algo,
            dek_wrapped: r.dek_wrapped,
            kek_version: r.kek_version as u32,
            created_at: r.created_at,
            updated_at: r.updated_at,
        }))
    }

    async fn list_secret_names(&self, scope: Option<Uuid>) -> Result<Vec<SecretMeta>> {
        let rows = sqlx::query!(
            r#"SELECT id, name, kek_version, created_at, updated_at FROM secrets
               WHERE ($1::uuid IS NULL OR tenant_id = $1) ORDER BY name"#,
            scope
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| SecretMeta {
                id: r.id,
                name: r.name,
                kek_version: r.kek_version as u32,
                created_at: r.created_at,
                updated_at: r.updated_at,
            })
            .collect())
    }

    async fn delete_secret(&self, id: Uuid) -> Result<()> {
        sqlx::query!("DELETE FROM secrets WHERE id = $1", id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn insert_kek_version(&self, version: u32, state: &str) -> Result<()> {
        sqlx::query!(
            "INSERT INTO kek_versions (version, state) VALUES ($1, $2)",
            version as i32,
            state
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_kek_versions(&self) -> Result<Vec<StoredKekVersion>> {
        let rows = sqlx::query!(
            r#"SELECT version, state, created_at, retired_at FROM kek_versions ORDER BY version"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| StoredKekVersion {
                version: r.version as u32,
                state: r.state,
                created_at: r.created_at,
                retired_at: r.retired_at,
            })
            .collect())
    }

    async fn set_kek_version_state(&self, version: u32, state: &str) -> Result<()> {
        sqlx::query!(
            r#"UPDATE kek_versions
               SET state = $2,
                   retired_at = CASE WHEN $2 = 'retired' THEN now() ELSE retired_at END
               WHERE version = $1"#,
            version as i32,
            state
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn rewrap_secret(&self, id: Uuid, dek_wrapped: &[u8], kek_version: u32) -> Result<()> {
        sqlx::query!(
            r#"UPDATE secrets SET dek_wrapped = $2, kek_version = $3, updated_at = now()
               WHERE id = $1"#,
            id,
            dek_wrapped,
            kek_version as i32
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn put_kek_share(&self, version: u32, node_id: Uuid, wrapped_kek: &[u8]) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO kek_shares (version, node_id, wrapped_kek) VALUES ($1, $2, $3)
               ON CONFLICT (version, node_id) DO UPDATE SET wrapped_kek = $3"#,
            version as i32,
            node_id,
            wrapped_kek
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn get_kek_share(&self, version: u32, node_id: Uuid) -> Result<Option<StoredKekShare>> {
        let rec = sqlx::query!(
            r#"SELECT version, node_id, wrapped_kek, acked_at
               FROM kek_shares WHERE version = $1 AND node_id = $2"#,
            version as i32,
            node_id
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(rec.map(|r| StoredKekShare {
            version: r.version as u32,
            node_id: r.node_id,
            wrapped_kek: r.wrapped_kek,
            acked_at: r.acked_at,
        }))
    }

    async fn ack_kek_share(&self, version: u32, node_id: Uuid) -> Result<()> {
        sqlx::query!(
            r#"UPDATE kek_shares SET acked_at = now()
               WHERE version = $1 AND node_id = $2 AND acked_at IS NULL"#,
            version as i32,
            node_id
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn delete_kek_shares(&self, version: u32) -> Result<()> {
        sqlx::query!(r#"DELETE FROM kek_shares WHERE version = $1"#, version as i32)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn upsert_node_key(
        &self,
        node_id: Uuid,
        key_version: u32,
        public_key: &[u8],
        status: &str,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO node_keys (node_id, key_version, public_key, status)
               VALUES ($1, $2, $3, $4)
               ON CONFLICT (node_id, key_version) DO UPDATE SET
                   public_key = $3, status = $4"#,
            node_id,
            key_version as i32,
            public_key,
            status
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn set_node_key_status(&self, node_id: Uuid, status: &str) -> Result<()> {
        sqlx::query!(
            r#"UPDATE node_keys
               SET status = $2,
                   approved_at = CASE WHEN $2 = 'approved' THEN now() ELSE NULL END
               WHERE node_id = $1"#,
            node_id,
            status
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn list_node_keys(&self) -> Result<Vec<StoredNodeKey>> {
        let rows = sqlx::query!(
            r#"SELECT node_id, key_version, public_key, status, created_at, approved_at
               FROM node_keys"#
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows
            .into_iter()
            .map(|r| StoredNodeKey {
                node_id: r.node_id,
                key_version: r.key_version as u32,
                public_key: r.public_key,
                status: r.status,
                created_at: r.created_at,
                approved_at: r.approved_at,
            })
            .collect())
    }
}

#[async_trait]
impl TenantStore for PgStore {
    async fn create_tenant(&self, name: &str) -> Result<Tenant> {
        let rec = sqlx::query!(
            "INSERT INTO tenants (name) VALUES ($1) RETURNING id, name, created_at",
            name
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(Tenant {
            id: rec.id,
            name: rec.name,
            created_at: rec.created_at,
        })
    }

    async fn get_tenant(&self, id: Uuid) -> Result<Option<Tenant>> {
        let rec = sqlx::query!("SELECT id, name, created_at FROM tenants WHERE id = $1", id)
            .fetch_optional(&self.pool)
            .await?;
        Ok(rec.map(|r| Tenant {
            id: r.id,
            name: r.name,
            created_at: r.created_at,
        }))
    }

    async fn list_tenants(&self) -> Result<Vec<Tenant>> {
        let rows = sqlx::query!("SELECT id, name, created_at FROM tenants ORDER BY name")
            .fetch_all(&self.pool)
            .await?;
        Ok(rows
            .into_iter()
            .map(|r| Tenant {
                id: r.id,
                name: r.name,
                created_at: r.created_at,
            })
            .collect())
    }
}

#[async_trait]
impl ConfigStore for PgStore {
    async fn create_db_config(
        &self,
        tenant_id: Uuid,
        engine: DbEngine,
        name: &str,
        host: &str,
        port: u16,
        username: &str,
        password_secret: &str,
        database: &str,
    ) -> Result<SharedDbConfig> {
        let port_i = port as i32;
        let id = match engine {
            DbEngine::PgSql => {
                sqlx::query!(
                    r#"INSERT INTO pgsql_configs (name, host, port, username, password_secret, database, tenant_id)
                       VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id"#,
                    name, host, port_i, username, password_secret, database, tenant_id
                )
                .fetch_one(&self.pool)
                .await?
                .id
            }
            DbEngine::MySql => {
                sqlx::query!(
                    r#"INSERT INTO mysql_configs (name, host, port, username, password_secret, database, tenant_id)
                       VALUES ($1, $2, $3, $4, $5, $6, $7) RETURNING id"#,
                    name, host, port_i, username, password_secret, database, tenant_id
                )
                .fetch_one(&self.pool)
                .await?
                .id
            }
        };
        Ok(SharedDbConfig {
            id,
            engine,
            name: name.to_string(),
            host: host.to_string(),
            port,
            username: username.to_string(),
            password_secret: password_secret.to_string(),
            database: database.to_string(),
            tenant_id,
        })
    }

    async fn get_db_config(&self, id: Uuid, scope: Option<Uuid>) -> Result<Option<SharedDbConfig>> {
        let row = sqlx::query!(
            r#"
            SELECT id AS "id!", 'pgsql' AS "engine!", name AS "name!", host AS "host!",
                   port AS "port!", username AS "username!", password_secret AS "password_secret!",
                   database AS "database!", tenant_id AS "tenant_id!"
            FROM pgsql_configs WHERE id = $1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR tenant_id = $2)
            UNION ALL
            SELECT id, 'mysql', name, host, port, username, password_secret, database, tenant_id
            FROM mysql_configs WHERE id = $1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR tenant_id = $2)
            "#,
            id,
            scope
        )
        .fetch_optional(&self.pool)
        .await?;
        row.map(|r| {
            Ok(SharedDbConfig {
                id: r.id,
                engine: r.engine.parse()?,
                name: r.name,
                host: r.host,
                port: r.port as u16,
                username: r.username,
                password_secret: r.password_secret,
                database: r.database,
                tenant_id: r.tenant_id,
            })
        })
        .transpose()
    }

    async fn list_db_configs(&self, scope: Option<Uuid>) -> Result<Vec<SharedDbConfig>> {
        let rows = sqlx::query!(
            r#"
            SELECT id AS "id!", 'pgsql' AS "engine!", name AS "name!", host AS "host!",
                   port AS "port!", username AS "username!", password_secret AS "password_secret!",
                   database AS "database!", tenant_id AS "tenant_id!"
            FROM pgsql_configs WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR tenant_id = $1)
            UNION ALL
            SELECT id, 'mysql', name, host, port, username, password_secret, database, tenant_id
            FROM mysql_configs WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR tenant_id = $1)
            ORDER BY 3
            "#,
            scope
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(SharedDbConfig {
                    id: r.id,
                    engine: r.engine.parse()?,
                    name: r.name,
                    host: r.host,
                    port: r.port as u16,
                    username: r.username,
                    password_secret: r.password_secret,
                    database: r.database,
                    tenant_id: r.tenant_id,
                })
            })
            .collect()
    }

    async fn update_db_config(
        &self,
        id: Uuid,
        name: Option<&str>,
        host: Option<&str>,
        port: Option<u16>,
        username: Option<&str>,
        password_secret: Option<&str>,
        database: Option<&str>,
    ) -> Result<SharedDbConfig> {
        let engine = self
            .get_db_config(id, None)
            .await?
            .ok_or_else(|| ArbiterError::NotFound(format!("db config {id}")))?
            .engine;
        let port_i = port.map(|p| p as i32);
        match engine {
            DbEngine::PgSql => {
                sqlx::query!(
                    r#"UPDATE pgsql_configs SET
                        name = COALESCE($2, name), host = COALESCE($3, host),
                        port = COALESCE($4, port), username = COALESCE($5, username),
                        password_secret = COALESCE($6, password_secret),
                        database = COALESCE($7, database)
                       WHERE id = $1 AND deleted_at IS NULL"#,
                    id, name, host, port_i, username, password_secret, database
                )
                .execute(&self.pool)
                .await?;
            }
            DbEngine::MySql => {
                sqlx::query!(
                    r#"UPDATE mysql_configs SET
                        name = COALESCE($2, name), host = COALESCE($3, host),
                        port = COALESCE($4, port), username = COALESCE($5, username),
                        password_secret = COALESCE($6, password_secret),
                        database = COALESCE($7, database)
                       WHERE id = $1 AND deleted_at IS NULL"#,
                    id, name, host, port_i, username, password_secret, database
                )
                .execute(&self.pool)
                .await?;
            }
        }
        self.get_db_config(id, None)
            .await?
            .ok_or_else(|| ArbiterError::NotFound(format!("db config {id}")))
    }

    async fn delete_db_config(&self, id: Uuid) -> Result<()> {
        sqlx::query!(
            "UPDATE pgsql_configs SET deleted_at = now() WHERE id = $1 AND deleted_at IS NULL",
            id
        )
        .execute(&self.pool)
        .await?;
        sqlx::query!(
            "UPDATE mysql_configs SET deleted_at = now() WHERE id = $1 AND deleted_at IS NULL",
            id
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }
}

fn mk_log_chunk(
    seq: i64,
    stream: String,
    content: String,
    created_at: DateTime<Utc>,
) -> Result<LogChunk> {
    Ok(LogChunk {
        seq,
        stream: stream.parse()?,
        content,
        created_at,
    })
}

/// The notification channel that wakes nodes waiting for deliveries to send.
const DELIVERIES_CHANNEL: &str = "arbiter_deliveries";

/// Writes an event and one pending delivery for each rule that should hear of it, inside
/// the caller's transaction. `only_rule` sends it to that rule alone (a test); otherwise
/// it goes to the tenant's enabled rules that cover `job_id`. Returns how many deliveries
/// were queued.
async fn record_event(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    event: &EventPayload,
    job_id: Option<Uuid>,
    run_id: Option<Uuid>,
    only_rule: Option<Uuid>,
) -> Result<Vec<Uuid>> {
    let payload = serde_json::to_value(event)
        .map_err(|e| ArbiterError::ExecutionError(format!("event payload: {e}")))?;
    sqlx::query!(
        r#"INSERT INTO events (id, tenant_id, kind, job_id, run_id, payload, created_at)
           VALUES ($1, $2, $3, $4, $5, $6, $7)"#,
        event.id,
        event.tenant_id,
        event.kind.to_string(),
        job_id,
        run_id,
        payload,
        event.created_at,
    )
    .execute(&mut **tx)
    .await?;

    let rules: Vec<Uuid> = match only_rule {
        Some(rule) => vec![rule],
        None => {
            sqlx::query_scalar!(
                r#"SELECT id FROM notification_rules
                   WHERE tenant_id = $1 AND enabled AND deleted_at IS NULL
                     AND (job_id IS NULL OR job_id = $2)"#,
                event.tenant_id,
                job_id,
            )
            .fetch_all(&mut **tx)
            .await?
        }
    };
    // Ids are made here and not by the database: gen_random_uuid() needs PostgreSQL 13.
    let mut deliveries = Vec::with_capacity(rules.len());
    for rule in rules {
        let id = Uuid::new_v4();
        sqlx::query!(
            r#"INSERT INTO notification_deliveries (id, rule_id, event_id, next_attempt_at, created_at)
               VALUES ($1, $2, $3, $4, $4)"#,
            id,
            rule,
            event.id,
            event.created_at,
        )
        .execute(&mut **tx)
        .await?;
        deliveries.push(id);
    }
    Ok(deliveries)
}

/// The event for a run that has just been finalized as failed, read back from the run row
/// inside the same transaction. Returns how many deliveries were queued.
async fn record_run_failed(
    tx: &mut sqlx::Transaction<'_, sqlx::Postgres>,
    run_id: Uuid,
) -> Result<usize> {
    let Some(r) = sqlx::query!(
        r#"SELECT jr.scheduled_for, jr.started_at, jr.finished_at, jr.attempt, jr.exit_code,
                  jr.error, j.id AS job_id, j.name AS job_name, j.tenant_id
           FROM job_runs jr JOIN jobs j ON j.id = jr.job_id
           WHERE jr.id = $1"#,
        run_id
    )
    .fetch_optional(&mut **tx)
    .await?
    else {
        return Ok(0);
    };
    let event = EventPayload::run_failed(
        Uuid::new_v4(),
        Utc::now(),
        r.tenant_id,
        EventJob { id: r.job_id, name: r.job_name },
        EventRun {
            id: run_id,
            scheduled_for: r.scheduled_for,
            started_at: r.started_at,
            finished_at: r.finished_at,
            attempt: r.attempt as u32,
            exit_code: r.exit_code,
            error: r.error,
        },
    );
    Ok(record_event(tx, &event, Some(r.job_id), Some(run_id), None).await?.len())
}

fn event_from_json(value: serde_json::Value) -> Result<EventPayload> {
    serde_json::from_value(value)
        .map_err(|e| ArbiterError::DatabaseError(format!("stored event payload: {e}")))
}

fn rule_not_found(id: Uuid) -> ArbiterError {
    ArbiterError::NotFound(format!("notification rule {id} not found"))
}

#[async_trait]
impl NotificationStore for PgStore {
    async fn create_notification_rule(
        &self,
        tenant_id: Uuid,
        name: &str,
        job_id: Option<Uuid>,
        url: &str,
        signing_secret: Option<&str>,
    ) -> Result<NotificationRule> {
        let id = Uuid::new_v4();
        let created_at = sqlx::query_scalar!(
            r#"INSERT INTO notification_rules (id, tenant_id, name, job_id, url, signing_secret)
               VALUES ($1, $2, $3, $4, $5, $6)
               RETURNING created_at"#,
            id,
            tenant_id,
            name,
            job_id,
            url,
            signing_secret,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(NotificationRule {
            id,
            tenant_id,
            name: name.to_string(),
            enabled: true,
            job_id,
            url: url.to_string(),
            signing_secret: signing_secret.map(str::to_string),
            created_at,
        })
    }

    async fn get_notification_rule(
        &self,
        id: Uuid,
        scope: Option<Uuid>,
    ) -> Result<Option<NotificationRule>> {
        let row = sqlx::query_as!(
            NotificationRule,
            r#"SELECT id, tenant_id, name, enabled, job_id, url, signing_secret, created_at
               FROM notification_rules
               WHERE id = $1 AND deleted_at IS NULL AND ($2::uuid IS NULL OR tenant_id = $2)"#,
            id,
            scope
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(row)
    }

    async fn list_notification_rules(&self, scope: Option<Uuid>) -> Result<Vec<NotificationRule>> {
        let rows = sqlx::query_as!(
            NotificationRule,
            r#"SELECT id, tenant_id, name, enabled, job_id, url, signing_secret, created_at
               FROM notification_rules
               WHERE deleted_at IS NULL AND ($1::uuid IS NULL OR tenant_id = $1)
               ORDER BY name, created_at"#,
            scope
        )
        .fetch_all(&self.pool)
        .await?;
        Ok(rows)
    }

    async fn update_notification_rule(
        &self,
        id: Uuid,
        changes: NotificationRuleUpdate,
    ) -> Result<NotificationRule> {
        // The two fields that may be empty take a flag saying whether to write them, since
        // NULL as a value cannot also mean "leave as it is".
        let row = sqlx::query_as!(
            NotificationRule,
            r#"UPDATE notification_rules
               SET name = COALESCE($2, name),
                   enabled = COALESCE($3, enabled),
                   url = COALESCE($4, url),
                   job_id = CASE WHEN $5 THEN $6 ELSE job_id END,
                   signing_secret = CASE WHEN $7 THEN $8 ELSE signing_secret END
               WHERE id = $1 AND deleted_at IS NULL
               RETURNING id, tenant_id, name, enabled, job_id, url, signing_secret, created_at"#,
            id,
            changes.name,
            changes.enabled,
            changes.url,
            changes.job_id.is_some(),
            changes.job_id.flatten(),
            changes.signing_secret.is_some(),
            changes.signing_secret.flatten(),
        )
        .fetch_optional(&self.pool)
        .await?;
        row.ok_or_else(|| rule_not_found(id))
    }

    async fn delete_notification_rule(&self, id: Uuid) -> Result<()> {
        let mut tx = self.pool.begin().await?;
        let res = sqlx::query!(
            "UPDATE notification_rules SET deleted_at = now() WHERE id = $1 AND deleted_at IS NULL",
            id
        )
        .execute(&mut *tx)
        .await?;
        if res.rows_affected() == 0 {
            return Err(rule_not_found(id));
        }
        // What was still waiting to be sent is closed rather than left in the queue.
        sqlx::query!(
            r#"UPDATE notification_deliveries
               SET state = 'failed', last_error = 'the rule was deleted', finished_at = now()
               WHERE rule_id = $1 AND state = 'pending'"#,
            id
        )
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(())
    }

    async fn queue_test_delivery(&self, rule_id: Uuid) -> Result<NotificationDelivery> {
        let mut tx = self.pool.begin().await?;
        let tenant_id = sqlx::query_scalar!(
            "SELECT tenant_id FROM notification_rules WHERE id = $1 AND deleted_at IS NULL",
            rule_id
        )
        .fetch_optional(&mut *tx)
        .await?
        .ok_or_else(|| rule_not_found(rule_id))?;
        let event = EventPayload::test(Uuid::new_v4(), Utc::now(), tenant_id);
        let ids = record_event(&mut tx, &event, None, None, Some(rule_id)).await?;
        tx.commit().await?;
        self.pg_notify_channel(DELIVERIES_CHANNEL).await;
        Ok(NotificationDelivery {
            id: ids[0],
            rule_id,
            created_at: event.created_at,
            event,
            state: DeliveryState::Pending,
            attempts: 0,
            response_status: None,
            last_error: None,
            finished_at: None,
        })
    }

    async fn list_notification_deliveries(
        &self,
        rule_id: Uuid,
        limit: u32,
    ) -> Result<Vec<NotificationDelivery>> {
        let rows = sqlx::query!(
            r#"SELECT d.id, d.state, d.attempts, d.response_status, d.last_error, d.created_at,
                      d.finished_at, e.payload
               FROM notification_deliveries d JOIN events e ON e.id = d.event_id
               WHERE d.rule_id = $1
               ORDER BY d.created_at DESC, d.id
               LIMIT $2"#,
            rule_id,
            limit as i64
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(NotificationDelivery {
                    id: r.id,
                    rule_id,
                    event: event_from_json(r.payload)?,
                    state: r.state.parse()?,
                    attempts: r.attempts as u32,
                    response_status: r.response_status.map(|s| s as u16),
                    last_error: r.last_error,
                    created_at: r.created_at,
                    finished_at: r.finished_at,
                })
            })
            .collect()
    }

    async fn claim_notification_deliveries(
        &self,
        limit: u32,
        lease_secs: u32,
    ) -> Result<Vec<ClaimedDelivery>> {
        // Counting the try and moving next_attempt_at past the lease is the claim: the row
        // stays pending, and is simply not due for anyone else until the lease is over.
        // SKIP LOCKED keeps nodes that claim at the same moment off each other's rows.
        let rows = sqlx::query!(
            r#"UPDATE notification_deliveries d
               SET attempts = d.attempts + 1,
                   next_attempt_at = now() + ($2::bigint || ' seconds')::interval
               FROM (
                   SELECT d2.id
                   FROM notification_deliveries d2
                   JOIN notification_rules r2 ON r2.id = d2.rule_id
                   WHERE d2.state = 'pending'
                     AND d2.next_attempt_at <= now()
                     AND r2.deleted_at IS NULL
                   ORDER BY d2.next_attempt_at
                   LIMIT $1
                   FOR UPDATE OF d2 SKIP LOCKED
               ) due, notification_rules r, events e
               WHERE d.id = due.id AND r.id = d.rule_id AND e.id = d.event_id
               RETURNING d.id AS "id!", d.attempts AS "attempts!", r.tenant_id AS "tenant_id!",
                         r.url AS "url!", r.signing_secret AS "signing_secret?",
                         e.payload AS "payload!""#,
            limit as i64,
            lease_secs as i64
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| {
                Ok(ClaimedDelivery {
                    id: r.id,
                    attempt: r.attempts as u32,
                    tenant_id: r.tenant_id,
                    url: r.url,
                    signing_secret: r.signing_secret,
                    event: event_from_json(r.payload)?,
                })
            })
            .collect()
    }

    async fn finish_notification_delivery(&self, id: Uuid, outcome: DeliveryOutcome) -> Result<()> {
        // Only a pending delivery is changed: one closed in the meantime (its rule was
        // deleted) stays closed.
        match outcome {
            DeliveryOutcome::Delivered { status } => {
                sqlx::query!(
                    r#"UPDATE notification_deliveries
                       SET state = 'delivered', response_status = $2, last_error = NULL,
                           finished_at = now()
                       WHERE id = $1 AND state = 'pending'"#,
                    id,
                    status as i32
                )
                .execute(&self.pool)
                .await?;
            }
            DeliveryOutcome::Retry { at, status, error } => {
                sqlx::query!(
                    r#"UPDATE notification_deliveries
                       SET next_attempt_at = $2, response_status = $3, last_error = $4
                       WHERE id = $1 AND state = 'pending'"#,
                    id,
                    at,
                    status.map(|s| s as i32),
                    error
                )
                .execute(&self.pool)
                .await?;
            }
            DeliveryOutcome::Failed { status, error } => {
                sqlx::query!(
                    r#"UPDATE notification_deliveries
                       SET state = 'failed', response_status = $2, last_error = $3,
                           finished_at = now()
                       WHERE id = $1 AND state = 'pending'"#,
                    id,
                    status.map(|s| s as i32),
                    error
                )
                .execute(&self.pool)
                .await?;
            }
        }
        Ok(())
    }

    async fn next_notification_delivery_at(&self) -> Result<Option<DateTime<Utc>>> {
        let next = sqlx::query_scalar!(
            "SELECT MIN(next_attempt_at) FROM notification_deliveries WHERE state = 'pending'"
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(next)
    }

    async fn await_notification_deliveries(&self) {
        self.pg_await_channel(DELIVERIES_CHANNEL).await;
    }
}

#[async_trait]
impl LogStore for PgStore {
    async fn append_run_log(
        &self,
        run_id: Uuid,
        attempt: u32,
        seq: i64,
        stream: LogStream,
        content: &str,
    ) -> Result<()> {
        sqlx::query!(
            r#"INSERT INTO run_log_chunks (run_id, attempt, seq, stream, content)
               VALUES ($1, $2, $3, $4, $5)
               ON CONFLICT (run_id, attempt, seq) DO NOTHING"#,
            run_id,
            attempt as i32,
            seq,
            stream.to_string(),
            content,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn read_run_log(
        &self,
        run_id: Uuid,
        attempt: u32,
        after_seq: Option<i64>,
        limit: u32,
    ) -> Result<Vec<LogChunk>> {
        let rows = sqlx::query!(
            r#"SELECT seq, stream, content, created_at
               FROM run_log_chunks
               WHERE run_id = $1 AND attempt = $2 AND ($3::bigint IS NULL OR seq > $3)
               ORDER BY seq ASC
               LIMIT $4"#,
            run_id,
            attempt as i32,
            after_seq,
            limit as i64,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| mk_log_chunk(r.seq, r.stream, r.content, r.created_at))
            .collect()
    }

    async fn read_run_log_tail(
        &self,
        run_id: Uuid,
        attempt: u32,
        before_seq: Option<i64>,
        limit: u32,
    ) -> Result<Vec<LogChunk>> {
        let rows = sqlx::query!(
            r#"SELECT seq, stream, content, created_at FROM (
                 SELECT seq, stream, content, created_at
                 FROM run_log_chunks
                 WHERE run_id = $1 AND attempt = $2 AND ($3::bigint IS NULL OR seq < $3)
                 ORDER BY seq DESC
                 LIMIT $4
               ) t ORDER BY seq ASC"#,
            run_id,
            attempt as i32,
            before_seq,
            limit as i64,
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|r| mk_log_chunk(r.seq, r.stream, r.content, r.created_at))
            .collect()
    }

    async fn run_log_size(&self, run_id: Uuid, attempt: u32) -> Result<LogSize> {
        let r = sqlx::query!(
            r#"SELECT COALESCE(SUM(octet_length(content)), 0)::bigint AS "bytes!",
                      COUNT(*)::bigint AS "count!", MAX(seq) AS "max_seq"
               FROM run_log_chunks WHERE run_id = $1 AND attempt = $2"#,
            run_id,
            attempt as i32,
        )
        .fetch_one(&self.pool)
        .await?;
        Ok(LogSize {
            total_bytes: r.bytes as u64,
            chunk_count: r.count as u64,
            max_seq: r.max_seq,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use sqlx::PgPool;
    use testcontainers::{ContainerAsync, runners::AsyncRunner};
    use testcontainers_modules::postgres;

    async fn setup_postgres_container() -> (ContainerAsync<postgres::Postgres>, String) {
        let container = postgres::Postgres::default().start().await.unwrap();
        let host_port = container.get_host_port_ipv4(5432).await.unwrap();

        (
            container,
            format!(
                "postgres://postgres:postgres@localhost:{}/postgres",
                host_port
            ),
        )
    }

    #[tokio::test]
    async fn test_insert_job() {
        let (_container, url) = setup_postgres_container().await;
        eprintln!("Postgres URL: {}", url);

        // Connecting a store creates the schema.
        PgStore::new(&url).await.unwrap();

        // Now you can run your actual code:
        let pool = PgPool::connect(&url).await.unwrap();

        sqlx::query("INSERT INTO jobs (id, name, runner_type) VALUES ($1, $2, $3)")
            .bind(uuid::Uuid::new_v4())
            .bind("test")
            .bind("shell")
            .execute(&pool)
            .await
            .unwrap();
    }
}
