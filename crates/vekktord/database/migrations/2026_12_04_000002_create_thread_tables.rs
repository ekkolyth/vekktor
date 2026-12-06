use laravel::db::AnyTransaction;

pub async fn migrate(tx: &mut AnyTransaction<'_>) -> laravel::Result<()> {
    tx.schema()
        .create("threads", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("project_id").nullable().constrained();
            table.foreign_ulid("worktree_id").nullable().constrained();
            table.string("title");
            table.string("provider");
            table.string("model");
            table.string("provider_session_id").nullable();
            table.timestamp("archived_at").nullable();
            table.timestamp("snoozed_until").nullable();
            table.timestamp("continue_at").nullable();
            table.timestamp("renamed_at").nullable();
            table.timestamp("read_at").nullable();
            table.timestamp("deleted_at").nullable();
            table.timestamp("created_at");
            table.timestamp("last_message_at");
            table.index(["deleted_at", "last_message_at"]);
            table.index(["worktree_id"]);
        })
        .await?;
    tx.schema()
        .create("messages", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.foreign_ulid("turn_id").nullable().constrained().null_on_delete();
            table.string("role");
            table.text("content");
            table.text("thinking").nullable();
            table.boolean("streaming").default(false);
            table.boolean("events_truncated").default(false);
            table.text("error").nullable();
            table.timestamp("created_at");
            table.index(["thread_id", "created_at"]);
        })
        .await?;
    tx.schema()
        .create("turns", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.string("status").default("pending");
            table.string("model");
            table.boolean("interrupt_requested").default(false);
            table.boolean("waiting_on_tasks").default(false);
            table.foreign_ulid("user_message_id").references("messages");
            table.foreign_ulid("assistant_message_id").nullable().references("messages").null_on_delete();
            table.string("secret_capability_hash").nullable();
            table.json("process_identity").nullable();
            table.boolean("usage_limited").default(false);
            table.timestamp("usage_resets_at").nullable();
            table.text("error").nullable();
            table.timestamp("created_at");
            table.timestamp("started_at").nullable();
            table.timestamp("completed_at").nullable();
            table.index(["thread_id", "created_at"]);
            table.index(["status"]);
            table.index(["secret_capability_hash"]);
        })
        .await?;
    tx.schema()
        .create("tasks", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("message_id").constrained().cascade_on_delete();
            table.string("native_task_id");
            table.string("tool_id").nullable();
            table.foreign_ulid("parent_task_id").nullable().references("tasks").null_on_delete();
            table.string("subagent_type").nullable();
            table.text("description");
            table.string("status").default("running");
            table.boolean("background").default(false);
            table.string("last_tool").nullable();
            table.text("summary").nullable();
            table.big_integer("tool_uses").nullable();
            table.big_integer("tokens").nullable();
            table.timestamp("started_at");
            table.timestamp("completed_at").nullable();
            table.index(["message_id", "started_at"]);
        })
        .await?;
    tx.schema()
        .create("tool_events", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("message_id").constrained().cascade_on_delete();
            table.foreign_ulid("task_id").nullable().constrained().null_on_delete();
            table.string("tool_id");
            table.string("name");
            table.text("preview").nullable();
            table.string("status").default("running");
            table.text("progress").nullable();
            table.long_text("output").nullable();
            table.boolean("output_truncated").default(false);
            table.boolean("risk_flagged").default(false);
            table.timestamp("started_at");
            table.timestamp("completed_at").nullable();
            table.index(["message_id", "started_at"]);
        })
        .await?;
    tx.schema()
        .create("queued_messages", |table| {
            table.ulid("id").primary();
            table.foreign_ulid("thread_id").constrained().cascade_on_delete();
            table.text("content");
            table.string("model");
            table.boolean("send_now_requested").default(false);
            table.timestamp("created_at");
            table.index(["thread_id", "created_at"]);
        })
        .await?;
    tx.schema()
        .create("attachments", |table| {
            table.ulid("id").primary();
            // no foreign key: uploads are staged before their thread exists
            table.ulid("thread_id");
            table.foreign_ulid("message_id").nullable().constrained().cascade_on_delete();
            table.foreign_ulid("queued_message_id").nullable().constrained().cascade_on_delete();
            table.string("name");
            table.string("mime");
            table.big_integer("size_bytes");
            table.text("storage_path");
            table.timestamp("created_at");
            table.timestamp("expires_at").nullable();
            table.index(["thread_id"]);
        })
        .await
}
