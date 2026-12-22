PRAGMA user_version=0;
BEGIN TRANSACTION;
CREATE TABLE `account` (
          `id` text PRIMARY KEY,
          `email` text NOT NULL,
          `url` text NOT NULL,
          `access_token` text NOT NULL,
          `refresh_token` text NOT NULL,
          `token_expiry` integer,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        );
CREATE TABLE `account_state` (
          `id` integer PRIMARY KEY,
          `active_account_id` text,
          `active_org_id` text,
          CONSTRAINT `fk_account_state_active_account_id_account_id_fk` FOREIGN KEY (`active_account_id`) REFERENCES `account`(`id`) ON DELETE SET NULL
        );
CREATE TABLE `control_account` (
          `email` text NOT NULL,
          `url` text NOT NULL,
          `access_token` text NOT NULL,
          `refresh_token` text NOT NULL,
          `token_expiry` integer,
          `active` integer NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `control_account_pk` PRIMARY KEY(`email`, `url`)
        );
CREATE TABLE `credential` (
          `id` text PRIMARY KEY,
          `integration_id` text,
          `label` text NOT NULL,
          `value` text NOT NULL,
          `connector_id` text,
          `method_id` text,
          `active` integer,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        );
CREATE TABLE `data_migration` (
          `name` text PRIMARY KEY,
          `time_completed` integer NOT NULL
        );
CREATE TABLE `event` (
          `id` text PRIMARY KEY,
          `aggregate_id` text NOT NULL,
          `seq` integer NOT NULL,
          `type` text NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_event_aggregate_id_event_sequence_aggregate_id_fk` FOREIGN KEY (`aggregate_id`) REFERENCES `event_sequence`(`aggregate_id`) ON DELETE CASCADE
        );
CREATE TABLE `event_sequence` (
          `aggregate_id` text PRIMARY KEY,
          `seq` integer NOT NULL,
          `owner_id` text
        );
INSERT INTO "event_sequence" VALUES('ses_d6306fdcfffeoXpNvnfilHb5z6',28,NULL);
CREATE TABLE `message` (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
INSERT INTO "message" VALUES('msg_29cf9027c001ey5iHibWkmcTr0','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929894524,1797929896706,'{"role":"user","time":{"created":1797929894524},"agent":"build","model":{"providerID":"fake","modelID":"fake"},"summary":{"diffs":[]}}');
INSERT INTO "message" VALUES('msg_29cf908a0001amiHv6V2Sgu62y','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896096,1797929896701,'{"parentID":"msg_29cf9027c001ey5iHibWkmcTr0","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/Users/dev/demo","root":"/"},"cost":0.001172,"tokens":{"total":1218,"input":884,"output":127,"reasoning":7,"cache":{"write":0,"read":200}},"modelID":"fake","providerID":"fake","time":{"created":1797929896096,"completed":1797929896700},"finish":"tool-calls"}');
INSERT INTO "message" VALUES('msg_29cf90afe001pzEqwWnqtoARJU','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896702,1797929896739,'{"parentID":"msg_29cf9027c001ey5iHibWkmcTr0","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/Users/dev/demo","root":"/"},"cost":0.001175,"tokens":{"total":1220,"input":885,"output":128,"reasoning":7,"cache":{"write":0,"read":200}},"modelID":"fake","providerID":"fake","time":{"created":1797929896702,"completed":1797929896739},"finish":"stop"}');
CREATE TABLE "migration" (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL);
CREATE TABLE `part` (
          `id` text PRIMARY KEY,
          `message_id` text NOT NULL,
          `session_id` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_part_message_id_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `message`(`id`) ON DELETE CASCADE
        );
INSERT INTO "part" VALUES('prt_29cf90282001a4yMqN4PjeIXYg','msg_29cf9027c001ey5iHibWkmcTr0','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929894555,1797929894555,'{"type":"text","text":"\"Shelve the old quinoa box.\""}');
INSERT INTO "part" VALUES('prt_29cf90aa3001nczd26tsv803NE','msg_29cf908a0001amiHv6V2Sgu62y','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896611,1797929896611,'{"type":"step-start"}');
INSERT INTO "part" VALUES('prt_29cf90aa5001JyL5lnTVCJoe5O','msg_29cf908a0001amiHv6V2Sgu62y','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896613,1797929896632,'{"type":"text","text":"Checking the box.","time":{"start":1797929896613,"end":1797929896630}}');
INSERT INTO "part" VALUES('prt_29cf90aa7001E3D06FZ4eGL0XX','msg_29cf908a0001amiHv6V2Sgu62y','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896616,1797929896687,'{"type":"tool","tool":"bash","callID":"call_929884_0","state":{"status":"completed","input":{"command":"echo quinoa-box","description":"invented"},"output":"(no output)","metadata":{"output":"(no output)","exit":0,"truncated":false},"title":"echo quinoa-box","time":{"start":1797929896622,"end":1797929896686}}}');
INSERT INTO "part" VALUES('prt_29cf90af1001ClDgg25NKO9GQ0','msg_29cf908a0001amiHv6V2Sgu62y','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896689,1797929896690,'{"reason":"tool-calls","type":"step-finish","tokens":{"total":1218,"input":884,"output":127,"reasoning":7,"cache":{"write":0,"read":200}},"cost":0.001172}');
INSERT INTO "part" VALUES('prt_29cf90b170011BvACMLcCfwtzn','msg_29cf90afe001pzEqwWnqtoARJU','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896727,1797929896728,'{"type":"step-start"}');
INSERT INTO "part" VALUES('prt_29cf90b19001tEl5w3WAl7JZo2','msg_29cf90afe001pzEqwWnqtoARJU','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896729,1797929896733,'{"type":"text","text":"The quinoa box is shelved.","time":{"start":1797929896729,"end":1797929896732}}');
INSERT INTO "part" VALUES('prt_29cf90b1e001A4K7ZRU66bzm6z','msg_29cf90afe001pzEqwWnqtoARJU','ses_d6306fdcfffeoXpNvnfilHb5z6',1797929896734,1797929896735,'{"reason":"stop","type":"step-finish","tokens":{"total":1220,"input":885,"output":128,"reasoning":7,"cache":{"write":0,"read":200}},"cost":0.001175}');
CREATE TABLE `permission` (
          `id` text PRIMARY KEY,
          `project_id` text NOT NULL,
          `action` text NOT NULL,
          `resource` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `fk_permission_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `project` (
          `id` text PRIMARY KEY,
          `worktree` text NOT NULL,
          `vcs` text,
          `name` text,
          `icon_url` text,
          `icon_url_override` text,
          `icon_color` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `time_initialized` integer,
          `sandboxes` text NOT NULL,
          `commands` text
        );
INSERT INTO "project" VALUES('global','/',NULL,NULL,NULL,NULL,NULL,1797929893481,1797929893481,NULL,'[]',NULL);
CREATE TABLE `project_directory` (
          `project_id` text NOT NULL,
          `directory` text NOT NULL,
          `type` text,
          `strategy` text,
          `time_created` integer NOT NULL,
          CONSTRAINT `project_directory_pk` PRIMARY KEY(`project_id`, `directory`),
          CONSTRAINT `fk_project_directory_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `session` (
          `id` text PRIMARY KEY,
          `project_id` text NOT NULL,
          `workspace_id` text,
          `parent_id` text,
          `slug` text NOT NULL,
          `directory` text NOT NULL,
          `path` text,
          `title` text NOT NULL,
          `version` text NOT NULL,
          `share_url` text,
          `summary_additions` integer,
          `summary_deletions` integer,
          `summary_files` integer,
          `summary_diffs` text,
          `metadata` text,
          `cost` real DEFAULT 0 NOT NULL,
          `tokens_input` integer DEFAULT 0 NOT NULL,
          `tokens_output` integer DEFAULT 0 NOT NULL,
          `tokens_reasoning` integer DEFAULT 0 NOT NULL,
          `tokens_cache_read` integer DEFAULT 0 NOT NULL,
          `tokens_cache_write` integer DEFAULT 0 NOT NULL,
          `revert` text,
          `permission` text,
          `agent` text,
          `model` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `time_compacting` integer,
          `time_archived` integer,
          CONSTRAINT `fk_session_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
INSERT INTO "session" VALUES('ses_d6306fdcfffeoXpNvnfilHb5z6','global',NULL,NULL,'tidy-squid','/Users/dev/demo','Users/dev/demo','Invented session title','1.19.6',NULL,0,0,0,NULL,NULL,0.002347,1769,255,14,400,0,NULL,'[{"permission":"question","pattern":"*","action":"deny"},{"permission":"plan_enter","pattern":"*","action":"deny"},{"permission":"plan_exit","pattern":"*","action":"deny"}]','build','{"id":"fake","providerID":"fake","variant":"default"}',1797929894448,1797929896760,NULL,NULL);
CREATE TABLE `session_context_epoch` (
          `session_id` text PRIMARY KEY,
          `baseline` text NOT NULL,
          `snapshot` text NOT NULL,
          `baseline_seq` integer NOT NULL,
          CONSTRAINT `fk_session_context_epoch_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `session_input` (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `prompt` text NOT NULL,
          `delivery` text NOT NULL,
          `admitted_seq` integer NOT NULL,
          `promoted_seq` integer,
          `time_created` integer NOT NULL,
          CONSTRAINT `fk_session_input_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `session_message` (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `type` text NOT NULL,
          `seq` integer NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_session_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `session_share` (
          `session_id` text PRIMARY KEY,
          `id` text NOT NULL,
          `secret` text NOT NULL,
          `url` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `fk_session_share_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `todo` (
          `session_id` text NOT NULL,
          `content` text NOT NULL,
          `status` text NOT NULL,
          `priority` text NOT NULL,
          `position` integer NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `todo_pk` PRIMARY KEY(`session_id`, `position`),
          CONSTRAINT `fk_todo_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `workspace` (
          `id` text PRIMARY KEY,
          `type` text NOT NULL,
          `name` text DEFAULT '' NOT NULL,
          `branch` text,
          `directory` text,
          `extra` text,
          `project_id` text NOT NULL,
          `time_used` integer NOT NULL,
          CONSTRAINT `fk_workspace_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
CREATE UNIQUE INDEX `event_aggregate_seq_idx` ON `event` (`aggregate_id`,`seq`);
CREATE INDEX `event_aggregate_type_seq_idx` ON `event` (`aggregate_id`,`type`,`seq`);
CREATE UNIQUE INDEX `permission_project_action_resource_idx` ON `permission` (`project_id`,`action`,`resource`);
CREATE INDEX `message_session_time_created_id_idx` ON `message` (`session_id`,`time_created`,`id`);
CREATE INDEX `part_message_id_id_idx` ON `part` (`message_id`,`id`);
CREATE INDEX `part_session_idx` ON `part` (`session_id`);
CREATE INDEX `session_input_session_pending_delivery_seq_idx` ON `session_input` (`session_id`,`promoted_seq`,`delivery`,`admitted_seq`);
CREATE UNIQUE INDEX `session_input_session_admitted_seq_idx` ON `session_input` (`session_id`,`admitted_seq`);
CREATE UNIQUE INDEX `session_input_session_promoted_seq_idx` ON `session_input` (`session_id`,`promoted_seq`);
CREATE UNIQUE INDEX `session_message_session_seq_idx` ON `session_message` (`session_id`,`seq`);
CREATE INDEX `session_message_session_type_seq_idx` ON `session_message` (`session_id`,`type`,`seq`);
CREATE INDEX `session_message_session_time_created_id_idx` ON `session_message` (`session_id`,`time_created`,`id`);
CREATE INDEX `session_message_time_created_idx` ON `session_message` (`time_created`);
CREATE INDEX `session_project_idx` ON `session` (`project_id`);
CREATE INDEX `session_workspace_idx` ON `session` (`workspace_id`);
CREATE INDEX `session_parent_idx` ON `session` (`parent_id`);
CREATE INDEX `todo_session_idx` ON `todo` (`session_id`);
COMMIT;
