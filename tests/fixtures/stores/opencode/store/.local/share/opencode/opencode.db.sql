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
CREATE TABLE `artifact` (
          `id` text PRIMARY KEY,
          `project_id` text NOT NULL,
          `session_id` text,
          `directory` text NOT NULL,
          `provider` text NOT NULL,
          `title` text NOT NULL,
          `entry` text NOT NULL,
          `url` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        , `visibility` text, `destination` text, `manifest` text DEFAULT '{"spa":false,"bindings":[],"crons":[]}' NOT NULL, `receipt` text);
CREATE TABLE `automation` (
          `id` text PRIMARY KEY,
          `project_id` text NOT NULL,
          `session_id` text,
          `directory` text NOT NULL,
          `name` text NOT NULL,
          `trigger` text NOT NULL,
          `tz` text NOT NULL,
          `action` text NOT NULL,
          `status` text DEFAULT 'active' NOT NULL,
          `next_due_at` integer,
          `expires_at` integer,
          `run_count` integer DEFAULT 0 NOT NULL,
          `failures` integer DEFAULT 0 NOT NULL,
          `last_run_at` integer,
          `last_message_id` text,
          `last_outcome` text,
          `last_output` text,
          `retry_at` integer,
          `state` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        , `event_position` text, `timeout` text);
CREATE TABLE `blob` (
          `hash` text PRIMARY KEY,
          `mime` text NOT NULL,
          `bytes` integer NOT NULL,
          `width` integer,
          `height` integer,
          `data` blob NOT NULL,
          `time_created` integer NOT NULL
        );
CREATE TABLE `blob_ref` (
          `session_id` text NOT NULL,
          `message_id` text NOT NULL,
          `hash` text NOT NULL,
          `seq` integer NOT NULL,
          CONSTRAINT `blob_ref_pk` PRIMARY KEY(`session_id`, `message_id`, `hash`),
          CONSTRAINT `fk_blob_ref_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE,
          CONSTRAINT `fk_blob_ref_hash_blob_hash_fk` FOREIGN KEY (`hash`) REFERENCES `blob`(`hash`) ON DELETE CASCADE
        );
CREATE TABLE `blob_ref_v2` (
          `session_id` text NOT NULL,
          `message_id` text NOT NULL,
          `blob_id` text NOT NULL,
          `seq` integer NOT NULL,
          CONSTRAINT `blob_ref_v2_pk` PRIMARY KEY(`session_id`, `message_id`, `blob_id`),
          CONSTRAINT `fk_blob_ref_v2_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE,
          CONSTRAINT `fk_blob_ref_v2_blob_id_blob_v2_id_fk` FOREIGN KEY (`blob_id`) REFERENCES `blob_v2`(`id`) ON DELETE CASCADE
        );
CREATE TABLE "blob_v2" (
          `id` text PRIMARY KEY,
          `session_id` text,
          `hash` text NOT NULL,
          `mime` text NOT NULL,
          `bytes` integer NOT NULL,
          `name` text,
          `width` integer,
          `height` integer,
          `duration_ms` integer,
          `metadata` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        );
CREATE TABLE `codemode_repl_blob` (
          `hash` text PRIMARY KEY,
          `bytes` integer NOT NULL,
          `data` blob NOT NULL
        );
CREATE TABLE `codemode_repl_blob_ref` (
          `session_id` text NOT NULL,
          `hash` text NOT NULL,
          CONSTRAINT `codemode_repl_blob_ref_pk` PRIMARY KEY(`session_id`, `hash`),
          CONSTRAINT `fk_codemode_repl_blob_ref_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `codemode_repl_session` (
          `session_id` text PRIMARY KEY,
          `visible_seq` integer NOT NULL,
          `root_blob` blob NOT NULL,
          `bytes` integer NOT NULL,
          `time_updated` integer NOT NULL, `metadata` text,
          CONSTRAINT `fk_codemode_repl_session_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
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
INSERT INTO "credential" VALUES('cred_invented','invented','invented','{"type":"key","key":"periwinkle"}',NULL,NULL,1,1797929975740,1797929975740);
CREATE TABLE `env_secret` (
          `id` text PRIMARY KEY,
          `name` text NOT NULL,
          `scope` text NOT NULL,
          `scope_key` text NOT NULL,
          `project_id` text,
          `value` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `fk_env_secret_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `event` (
          `id` text PRIMARY KEY,
          `aggregate_id` text NOT NULL,
          `seq` integer NOT NULL,
          `type` text NOT NULL,
          `data` text NOT NULL, `created` integer DEFAULT 0 NOT NULL,
          CONSTRAINT `fk_event_aggregate_id_event_sequence_aggregate_id_fk` FOREIGN KEY (`aggregate_id`) REFERENCES `event_sequence`(`aggregate_id`) ON DELETE CASCADE
        );
CREATE TABLE `event_sequence` (
          `aggregate_id` text PRIMARY KEY,
          `seq` integer NOT NULL,
          `owner_id` text
        );
INSERT INTO "event_sequence" VALUES('ses_d630726dfffeSXTqZ1byimIgZ9',3,NULL);
INSERT INTO "event_sequence" VALUES('ses_d6306ee2bffeisP70mWGicKTtK',106,NULL);
INSERT INTO "event_sequence" VALUES('ses_d63067f7effezQ8CRUfw6KFFbM',23,NULL);
INSERT INTO "event_sequence" VALUES('ses_d63066815ffe1giPJxqv791rMQ',27,NULL);
INSERT INTO "event_sequence" VALUES('ses_d63063c5effeOVFwV8837o355h',21,NULL);
INSERT INTO "event_sequence" VALUES('ses_d63060cc9ffeK2dHiYib5b2oXy',33,NULL);
INSERT INTO "event_sequence" VALUES('ses_d630609f0ffeydRS5sCbsnjwxW',21,NULL);
INSERT INTO "event_sequence" VALUES('ses_d6305faf7ffeSesKywN2EmgJK8',37,NULL);
INSERT INTO "event_sequence" VALUES('ses_d6305e674ffeqyL45Qke0D0a7l',118,NULL);
INSERT INTO "event_sequence" VALUES('ses_d6305c88affein9Y4iqKKAWRDd',45,NULL);
CREATE TABLE `instruction_blob` (
          `hash` text PRIMARY KEY,
          `value` text
        );
INSERT INTO "instruction_blob" VALUES('ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56','"Invented instruction text."');
INSERT INTO "instruction_blob" VALUES('8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9','"Invented instruction text."');
INSERT INTO "instruction_blob" VALUES('f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d','"Invented instruction text."');
INSERT INTO "instruction_blob" VALUES('2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5','"Invented instruction text."');
INSERT INTO "instruction_blob" VALUES('519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a','"Invented instruction text."');
CREATE TABLE `instruction_entry` (
          `session_id` text NOT NULL,
          `key` text NOT NULL,
          `value` text,
          `removed` integer DEFAULT false NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `instruction_entry_pk` PRIMARY KEY(`session_id`, `key`),
          CONSTRAINT `fk_instruction_entry_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `instruction_state` (
          `session_id` text PRIMARY KEY,
          `epoch_start` integer NOT NULL,
          `through_seq` integer NOT NULL,
          `initial_values` text NOT NULL,
          `current_values` text NOT NULL,
          CONSTRAINT `fk_instruction_state_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
INSERT INTO "instruction_state" VALUES('ses_d6306ee2bffeisP70mWGicKTtK',98,98,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d63067f7effezQ8CRUfw6KFFbM',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d63066815ffe1giPJxqv791rMQ',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d63063c5effeOVFwV8837o355h',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d63060cc9ffeK2dHiYib5b2oXy',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d630609f0ffeydRS5sCbsnjwxW',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d6305faf7ffeSesKywN2EmgJK8',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d6305e674ffeqyL45Qke0D0a7l',98,98,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
INSERT INTO "instruction_state" VALUES('ses_d6305c88affein9Y4iqKKAWRDd',3,3,'{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}','{"core/codemode":"ec0ed8957d849224e1b99dcc49a594274cb6caa2343bbcfa384aa226611d7d56","core/skill-guidance":"8394362d28c82fa4d13c7a9f5568c05680f6687e07db8f426a0e3c92f3027dc9","core/date":"f1e4e6f534149d235a1fe509229abfe3e8ae4ba67eedbe26b0e04c33cbd9166d","core/environment":"2b6dcd7818b9db2629110c063f1e904b23a24a6be795f2fbe3d9d7c7442db5f5","core/temp-dir":"519b88f203ae04f2ca2ba86f4d7c2fff6bf29bd73446142711231e779991d57a"}');
CREATE TABLE `job` (
          `notification_id` text PRIMARY KEY,
          `id` text NOT NULL,
          `session_id` text NOT NULL,
          `child_session_id` text,
          `kind` text NOT NULL,
          `title` text,
          `status` text NOT NULL,
          `output` text,
          `error` text,
          `recovery` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        );
CREATE TABLE `kv` (
          `key` text PRIMARY KEY,
          `value` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL
        );
INSERT INTO "kv" VALUES('project.icon.discovery_version','2',1797929898096,1797929898096);
INSERT INTO "kv" VALUES('migration.v1-v2','{"phase":"completed"}',1797929898135,1797929898303);
CREATE TABLE `machine` (
          `id` text PRIMARY KEY,
          `time_created` integer NOT NULL
        , `key` text);
CREATE TABLE `message` (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_message_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
INSERT INTO "message" VALUES('msg_29cf8d9510012ljxroL6ueig41','ses_d630726dfffeSXTqZ1byimIgZ9',1797929883985,1797929890822,'{"role":"user","time":{"created":1797929883985},"agent":"build","model":{"providerID":"fake","modelID":"fake"},"summary":{"diffs":[]}}');
INSERT INTO "message" VALUES('msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9',1797929888168,1797929890632,'{"parentID":"msg_29cf8d9510012ljxroL6ueig41","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/Users/dev/demo","root":"/"},"cost":0.001163,"tokens":{"total":1212,"input":881,"output":124,"reasoning":7,"cache":{"write":0,"read":200}},"modelID":"fake","providerID":"fake","time":{"created":1797929888168,"completed":1797929890631},"finish":"tool-calls"}');
INSERT INTO "message" VALUES('msg_29cf8f3b20010vnetxsnoNFUyr','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890738,1797929890989,'{"parentID":"msg_29cf8d9510012ljxroL6ueig41","role":"assistant","mode":"build","agent":"build","path":{"cwd":"/Users/dev/demo","root":"/"},"cost":0.001166,"tokens":{"total":1214,"input":882,"output":125,"reasoning":7,"cache":{"write":0,"read":200}},"modelID":"fake","providerID":"fake","time":{"created":1797929890738,"completed":1797929890988},"finish":"stop"}');
CREATE TABLE "migration" (id TEXT PRIMARY KEY, time_completed INTEGER NOT NULL);
INSERT INTO "migration" VALUES('20260127222353_familiar_lady_ursula',1797930940895);
INSERT INTO "migration" VALUES('20260211171708_add_project_commands',1797930940895);
INSERT INTO "migration" VALUES('20260213144116_wakeful_the_professor',1797930940895);
INSERT INTO "migration" VALUES('20260225215848_workspace',1797930940895);
INSERT INTO "migration" VALUES('20260227213759_add_session_workspace_id',1797930940895);
INSERT INTO "migration" VALUES('20260228203230_blue_harpoon',1797930940895);
INSERT INTO "migration" VALUES('20260303231226_add_workspace_fields',1797930940895);
INSERT INTO "migration" VALUES('20260309230000_move_org_to_state',1797930940895);
INSERT INTO "migration" VALUES('20260312043431_session_message_cursor',1797930940895);
INSERT INTO "migration" VALUES('20260323234822_events',1797930940895);
INSERT INTO "migration" VALUES('20260410174513_workspace-name',1797930940895);
INSERT INTO "migration" VALUES('20260413175956_chief_energizer',1797930940895);
INSERT INTO "migration" VALUES('20260423070820_add_icon_url_override',1797930940895);
INSERT INTO "migration" VALUES('20260427172553_slow_nightmare',1797930940895);
INSERT INTO "migration" VALUES('20260428004200_add_session_path',1797930940895);
INSERT INTO "migration" VALUES('20260501142318_next_venus',1797930940895);
INSERT INTO "migration" VALUES('20260504145000_add_sync_owner',1797930940895);
INSERT INTO "migration" VALUES('20260507164347_add_workspace_time',1797930940895);
INSERT INTO "migration" VALUES('20260510033149_session_usage',1797930940895);
INSERT INTO "migration" VALUES('20260511000411_data_migration_state',1797930940896);
INSERT INTO "migration" VALUES('20260511173437_session-metadata',1797930940896);
INSERT INTO "migration" VALUES('20260601010001_normalize_storage_paths',1797930940896);
INSERT INTO "migration" VALUES('20260601202201_amazing_prowler',1797930940896);
INSERT INTO "migration" VALUES('20260602002951_lowly_union_jack',1797930940896);
INSERT INTO "migration" VALUES('20260602182828_add_project_directories',1797930940896);
INSERT INTO "migration" VALUES('20260603001617_session_message_projection_indexes',1797930940896);
INSERT INTO "migration" VALUES('20260603040000_session_message_projection_order',1797930940896);
INSERT INTO "migration" VALUES('20260603141458_session_input_inbox',1797930940896);
INSERT INTO "migration" VALUES('20260603160727_jittery_ezekiel_stane',1797930940896);
INSERT INTO "migration" VALUES('20260604172448_event_sourced_session_input',1797930940896);
INSERT INTO "migration" VALUES('20260605003541_add_session_context_snapshot',1797930940896);
INSERT INTO "migration" VALUES('20260605042240_add_context_epoch_agent',1797930940896);
INSERT INTO "migration" VALUES('20260611035744_credential',1797930940896);
INSERT INTO "migration" VALUES('20260611192811_lush_chimera',1797930940896);
INSERT INTO "migration" VALUES('20260612174303_project_dir_strategy',1797930940896);
INSERT INTO "migration" VALUES('20260622142730_simplify_session_context_epoch',1797930940896);
INSERT INTO "migration" VALUES('20260622170816_reset_v2_session_state',1797930940896);
INSERT INTO "migration" VALUES('20260622202450_simplify_session_input',1797930940896);
INSERT INTO "migration" VALUES('20260804233008_loose_psylocke',1797930941660);
INSERT INTO "migration" VALUES('20260805200742_import_legacy_credentials',1797930941667);
INSERT INTO "migration" VALUES('20260808023530_workspace_domain',1797930941668);
INSERT INTO "migration" VALUES('20260811161259_execution_claim_attempts',1797930941675);
INSERT INTO "migration" VALUES('20260812181746_session_inbox',1797930941676);
INSERT INTO "migration" VALUES('20260812213948_worktree',1797930941677);
INSERT INTO "migration" VALUES('20260819222447_session_viewed_state',1797930941678);
INSERT INTO "migration" VALUES('20260823191254_nullable_workspace_binding',1797930941680);
INSERT INTO "migration" VALUES('20260910120000_clear_v1_session_permission',1797930941681);
INSERT INTO "migration" VALUES('20260923013825_project_time_active',1797930941682);
INSERT INTO "migration" VALUES('20261007190000_azure_cli_external_credential',1797930941682);
INSERT INTO "migration" VALUES('20261010180456_project_time_archived',1797930941683);
INSERT INTO "migration" VALUES('20261024002554_session_allowance',1797930941684);
INSERT INTO "migration" VALUES('20261024175301_drop_session_allowance',1797930941687);
INSERT INTO "migration" VALUES('20261025123711_blob',1797930941688);
INSERT INTO "migration" VALUES('20261025154125_drop_session_pending',1797930941689);
INSERT INTO "migration" VALUES('20261026223005_schedule',1797930941689);
INSERT INTO "migration" VALUES('20261029002625_session_part',1797930941690);
INSERT INTO "migration" VALUES('20261029073502_session_time_busy',1797930941691);
INSERT INTO "migration" VALUES('20261029165540_schedule_checks',1797930941692);
INSERT INTO "migration" VALUES('20261030054400_job',1797930941693);
INSERT INTO "migration" VALUES('20261116043204_automation',1797930941695);
INSERT INTO "migration" VALUES('20261116181958_automation_event_position',1797930941696);
INSERT INTO "migration" VALUES('20261116213417_automation_active_index',1797930941696);
INSERT INTO "migration" VALUES('20261119211416_machine',1797930941697);
INSERT INTO "migration" VALUES('20261120004954_machine-key',1797930941697);
INSERT INTO "migration" VALUES('20261123115523_space',1797930941698);
INSERT INTO "migration" VALUES('20261125001949_artifact',1797930941698);
INSERT INTO "migration" VALUES('20261125002931_artifact-provider',1797930941699);
INSERT INTO "migration" VALUES('20261130201611_blob_catalog',1797930941702);
INSERT INTO "migration" VALUES('20261201211559_inbox_wake_on_restart',1797930941703);
INSERT INTO "migration" VALUES('20261202041631_blob_hash',1797930941705);
INSERT INTO "migration" VALUES('20261202051500_blob_hash_cleanup',1797930941706);
INSERT INTO "migration" VALUES('20261203211648_session_parent_time_updated',1797930941706);
INSERT INTO "migration" VALUES('20261206024613_codemode_repl',1797930941707);
INSERT INTO "migration" VALUES('20261206082423_codemode_repl_metadata',1797930941711);
INSERT INTO "migration" VALUES('20261209143635_add_env_secret',1797930941712);
INSERT INTO "migration" VALUES('20261209191917_session_media_blobs',1797930941713);
INSERT INTO "migration" VALUES('20261210063519_automation_timeout',1797930941713);
INSERT INTO "migration" VALUES('20261211112203_session_asset',1797930941713);
CREATE TABLE `part` (
          `id` text PRIMARY KEY,
          `message_id` text NOT NULL,
          `session_id` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_part_message_id_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `message`(`id`) ON DELETE CASCADE
        );
INSERT INTO "part" VALUES('prt_29cf8d954001Hv3Z6TR3i17cg1','msg_29cf8d9510012ljxroL6ueig41','ses_d630726dfffeSXTqZ1byimIgZ9',1797929883993,1797929883996,'{"type":"text","text":"\"Label the old damson shelf.\""}');
INSERT INTO "part" VALUES('prt_29cf8f1d7001xPjIRTuF1e9Rsk','msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890263,1797929890264,'{"type":"step-start"}');
INSERT INTO "part" VALUES('prt_29cf8f1da001a5DbfjquT1s8Sh','msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890266,1797929890393,'{"type":"text","text":"Looking at the shelf.","time":{"start":1797929890266,"end":1797929890392}}');
INSERT INTO "part" VALUES('prt_29cf8f1de001KXFsx3ZaUc41vO','msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890270,1797929890612,'{"type":"tool","tool":"bash","callID":"call_929881_0","state":{"status":"completed","input":{"command":"echo damson-jars","description":"invented"},"output":"damson-jars\n","metadata":{"output":"damson-jars\n","exit":0,"truncated":false},"title":"echo damson-jars","time":{"start":1797929890366,"end":1797929890611}}}');
INSERT INTO "part" VALUES('prt_29cf8f244001pne0TCru1irc0J','msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890372,1797929890625,'{"type":"tool","tool":"read","callID":"call_929881_1","state":{"status":"completed","input":{"filePath":"/Users/dev/demo/note.txt"},"output":"<path>/Users/dev/demo/note.txt</path>\n<type>file</type>\n<content>\n1: apples: 3\n\n(End of file - total 1 lines)\n</content>","metadata":{"preview":"apples: 3","truncated":false,"loaded":[],"display":{"type":"file","path":"/Users/dev/demo/note.txt","text":"apples: 3","lineStart":1,"lineEnd":1,"totalLines":1,"truncated":false}},"title":"Users/dev/demo/note.txt","time":{"start":1797929890387,"end":1797929890624}}}');
INSERT INTO "part" VALUES('prt_29cf8f343001gefXmeLO5LxqJI','msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890627,1797929890628,'{"reason":"tool-calls","type":"step-finish","tokens":{"total":1212,"input":881,"output":124,"reasoning":7,"cache":{"write":0,"read":200}},"cost":0.001163}');
INSERT INTO "part" VALUES('prt_29cf8f494001Zs2T1fSJ2osx4e','msg_29cf8f3b20010vnetxsnoNFUyr','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890964,1797929890965,'{"type":"step-start"}');
INSERT INTO "part" VALUES('prt_29cf8f49c001DV3X8hApnIAW1A','msg_29cf8f3b20010vnetxsnoNFUyr','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890972,1797929890976,'{"type":"text","text":"The damson shelf is labelled.","time":{"start":1797929890972,"end":1797929890975}}');
INSERT INTO "part" VALUES('prt_29cf8f4a3001aI6nxvybmN2aM2','msg_29cf8f3b20010vnetxsnoNFUyr','ses_d630726dfffeSXTqZ1byimIgZ9',1797929890979,1797929890980,'{"reason":"stop","type":"step-finish","tokens":{"total":1214,"input":882,"output":125,"reasoning":7,"cache":{"write":0,"read":200}},"cost":0.001166}');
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
        , `time_active` integer DEFAULT 0 NOT NULL, `time_archived` integer);
INSERT INTO "project" VALUES('global','/',NULL,NULL,NULL,NULL,NULL,1797929882921,1797929882921,NULL,'[]',NULL,1797929882921,NULL);
INSERT INTO "project" VALUES('742001e4875b3aa280f6f3ef768844eca822c540','/Users/dev/demo',NULL,NULL,NULL,NULL,NULL,1797929898297,1797929898297,NULL,'[]',NULL,1797929996515,NULL);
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
INSERT INTO "session" VALUES('ses_d630726dfffeSXTqZ1byimIgZ9','global',NULL,NULL,'gentle-river','/Users/dev/demo','Users/dev/demo','Invented session title','1.19.6',NULL,0,0,0,NULL,NULL,0.002329,1763,249,14,400,0,NULL,'[{"permission":"question","pattern":"*","action":"deny"},{"permission":"plan_enter","pattern":"*","action":"deny"},{"permission":"plan_exit","pattern":"*","action":"deny"}]','build','{"id":"fake","providerID":"fake","variant":"default"}',1797929883936,1797929891096,NULL,NULL);
CREATE TABLE `session_asset` (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `message_id` text NOT NULL,
          `seq` integer NOT NULL,
          `position` integer NOT NULL,
          `call_id` text,
          `source` text NOT NULL,
          `type` text NOT NULL,
          `mime` text NOT NULL,
          `name` text,
          `key` text NOT NULL,
          `blob_id` text,
          `path` text,
          `environment_id` text,
          `bytes` integer,
          `width` integer,
          `height` integer,
          `duration_ms` integer,
          `text` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `fk_session_asset_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE,
          CONSTRAINT `fk_session_asset_blob_id_blob_v2_id_fk` FOREIGN KEY (`blob_id`) REFERENCES `blob_v2`(`id`) ON DELETE SET NULL
        );
CREATE TABLE `session_inbox` (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `type` text NOT NULL,
          `payload` text NOT NULL,
          `delivery` text NOT NULL,
          `enqueued_seq` integer NOT NULL,
          `time_created` integer NOT NULL, `wake_on_restart` integer DEFAULT false NOT NULL,
          CONSTRAINT `fk_session_inbox_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
CREATE TABLE "session_message" (
          `id` text PRIMARY KEY,
          `session_id` text NOT NULL,
          `type` text NOT NULL,
          `seq` integer NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `fk_session_message_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
INSERT INTO "session_message" VALUES('msg_29cf8d9510012ljxroL6ueig41','ses_d630726dfffeSXTqZ1byimIgZ9','user',0,1797929883985,1797929890822,'{"text":"\"Label the old damson shelf.\"","time":{"created":1797929883985}}');
INSERT INTO "session_message" VALUES('msg_29cf8e9a8001cOhLnkDgHvb5yY','ses_d630726dfffeSXTqZ1byimIgZ9','assistant',1,1797929888168,1797929890632,'{"agent":"build","model":{"providerID":"fake","id":"fake","variant":"default"},"content":[{"type":"text","text":"Looking at the shelf."},{"type":"tool","id":"call_929881_0","name":"bash","state":{"status":"completed","input":{"command":"echo damson-jars","description":"invented"},"content":[{"type":"text","text":"damson-jars\n"}],"metadata":{"output":"damson-jars\n","exit":0,"truncated":false}},"time":{"created":1797929890366,"completed":1797929890611}},{"type":"tool","id":"call_929881_1","name":"read","state":{"status":"completed","input":{"filePath":"/Users/dev/demo/note.txt"},"content":[{"type":"text","text":"<path>/Users/dev/demo/note.txt</path>\n<type>file</type>\n<content>\n1: apples: 3\n\n(End of file - total 1 lines)\n</content>"}],"metadata":{"preview":"apples: 3","truncated":false,"loaded":[],"display":{"type":"file","path":"/Users/dev/demo/note.txt","text":"apples: 3","lineStart":1,"lineEnd":1,"totalLines":1,"truncated":false}}},"time":{"created":1797929890387,"completed":1797929890624}}],"finish":"tool-calls","cost":0.001163,"tokens":{"input":881,"output":124,"reasoning":7,"cache":{"read":200,"write":0}},"time":{"created":1797929888168,"completed":1797929890632}}');
INSERT INTO "session_message" VALUES('msg_29cf8f3b20010vnetxsnoNFUyr','ses_d630726dfffeSXTqZ1byimIgZ9','assistant',2,1797929890738,1797929890989,'{"agent":"build","model":{"providerID":"fake","id":"fake","variant":"default"},"content":[{"type":"text","text":"The damson shelf is labelled."}],"finish":"stop","cost":0.001166,"tokens":{"input":882,"output":125,"reasoning":7,"cache":{"read":200,"write":0}},"time":{"created":1797929890738,"completed":1797929890989}}');
INSERT INTO "session_message" VALUES('msg_29cf8f3b2001t8JOsLUImituZ3','ses_d630726dfffeSXTqZ1byimIgZ9','system',3,1797929890738,1797929890989,'{"text":"Invented note that the tools changed.","time":{"created":1797929890738}}');
INSERT INTO "session_message" VALUES('msg_29cf91384001vptqRBod8NZEMG','ses_d6306ee2bffeisP70mWGicKTtK','user',4,1797929900303,1797929900308,'{"time":{"created":1797929900303},"text":"Check the kumquat pantry list.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf91a13001NY3N7VbFXV0eo3','ses_d6306ee2bffeisP70mWGicKTtK','assistant',7,1797929900571,1797929901315,'{"time":{"created":1797929900571,"firstToken":1797929900675,"streamed":1797929900724,"completed":1797929901314},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001181,"tokens":{"input":887,"output":130,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf91d250011ShlVhpX5aab4B','ses_d6306ee2bffeisP70mWGicKTtK','assistant',19,1797929901357,1797929901633,'{"time":{"created":1797929901357,"firstToken":1797929901377,"streamed":1797929901383,"completed":1797929901632},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001184,"tokens":{"input":888,"output":131,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf91e46001dE1aHcmIk2Y02b','ses_d6306ee2bffeisP70mWGicKTtK','assistant',33,1797929901651,1797929901691,'{"time":{"created":1797929901651,"firstToken":1797929901659,"streamed":1797929901681,"completed":1797929901691},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001187,"tokens":{"input":889,"output":132,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf91e810011k1W4sDoix6csh','ses_d6306ee2bffeisP70mWGicKTtK','assistant',43,1797929901700,1797929901997,'{"time":{"created":1797929901700,"firstToken":1797929901711,"streamed":1797929901717,"completed":1797929901996},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.00119,"tokens":{"input":890,"output":133,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf91fc2001BoJrT0jD42t62F','ses_d6306ee2bffeisP70mWGicKTtK','assistant',53,1797929902029,1797929902052,'{"time":{"created":1797929902029,"firstToken":1797929902049,"streamed":1797929902051,"completed":1797929902051},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001193,"tokens":{"input":891,"output":134,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf91fed001fZLxRx9zHOi0QK','ses_d6306ee2bffeisP70mWGicKTtK','idle',59,1797929902062,1797929902064,'{"time":{"created":1797929902062},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf92e77001pATTCTksUBb9Hv','ses_d6306ee2bffeisP70mWGicKTtK','user',62,1797929907568,1797929907569,'{"time":{"created":1797929907568},"text":"Now ripen the marzipan in the background.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf935d2001Mv0hbFefUdnaNe','ses_d6306ee2bffeisP70mWGicKTtK','assistant',63,1797929907703,1797929908355,'{"time":{"created":1797929907703,"firstToken":1797929907778,"streamed":1797929907844,"completed":1797929908354},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001196,"tokens":{"input":892,"output":135,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf93896001awvT8eTglJXRoT','ses_d6306ee2bffeisP70mWGicKTtK','assistant',73,1797929908399,1797929908484,'{"time":{"created":1797929908399,"firstToken":1797929908453,"streamed":1797929908471,"completed":1797929908483},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001199,"tokens":{"input":893,"output":136,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9390a001d99ETEYtJUhg4O','ses_d6306ee2bffeisP70mWGicKTtK','idle',79,1797929908490,1797929908491,'{"time":{"created":1797929908490},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf93872001Lf2doGRUXcszO7','ses_d6306ee2bffeisP70mWGicKTtK','synthetic',82,1797929910381,1797929910382,'{"metadata":{"source":"shell","shellID":"sh_29cf936ee001gwJDV6ULYKFDdu","jobID":"sh_29cf936ee001gwJDV6ULYKFDdu","state":"completed","truncated":false,"exit":0,"outputLength":13},"time":{"created":1797929910381},"text":"<background-result kind=\"shell\" id=\"sh_29cf936ee001gwJDV6ULYKFDdu\" state=\"completed\" command=\"sleep 2; echo quince-ready\">\nquince-ready\n\n</background-result>","description":"sleep 2; echo quince-ready"}');
INSERT INTO "session_message" VALUES('msg_29cf94072001iW9lwgCkCPKnE8','ses_d6306ee2bffeisP70mWGicKTtK','assistant',83,1797929910389,1797929910414,'{"time":{"created":1797929910389,"firstToken":1797929910403,"streamed":1797929910412,"completed":1797929910414},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001202,"tokens":{"input":894,"output":137,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf94091001g70qSOGumZCd4x','ses_d6306ee2bffeisP70mWGicKTtK','idle',89,1797929910417,1797929910417,'{"time":{"created":1797929910417},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf94c390013n2OE71RbauGN4','ses_d6306ee2bffeisP70mWGicKTtK','compaction',96,1797929921805,1797929922374,'{"metadata":{"keepID":"msg_29cf92e77001pATTCTksUBb9Hv"},"time":{"created":1797929921805},"status":"completed","reason":"manual","model":{"id":"fake","providerID":"fake"},"summary":"## Objective\n- Invented summary: check the pantry and ripen the marzipan.\n\n## Requirements\n- (none)\n\n## Decisions\n- (none)\n\n## Work State\n### Completed\n- The pantry check.\n\n### Active\n- (none)\n\n### Blocked\n- (none)\n\n## Next Move\n1. (none)\n\n## Relevant Files\n- (none)","cost":0.001205,"tokens":{"input":895,"output":138,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf96180001Vl9aW23W3wR20a','ses_d6306ee2bffeisP70mWGicKTtK','user',99,1797929922384,1797929922384,'{"time":{"created":1797929922384},"text":"Note the after-summary lemon.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf96f5c001R4LT2WxHP8Al0u','ses_d6306ee2bffeisP70mWGicKTtK','assistant',100,1797929922481,1797929922605,'{"time":{"created":1797929922481,"firstToken":1797929922588,"streamed":1797929922600,"completed":1797929922604},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001208,"tokens":{"input":896,"output":139,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf97033001pdVDtuLGgwDHR6','ses_d6306ee2bffeisP70mWGicKTtK','idle',106,1797929922611,1797929922612,'{"time":{"created":1797929922611},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf980930011bvAeGsZuZ5jSY','ses_d63067f7effezQ8CRUfw6KFFbM','user',4,1797929928852,1797929928852,'{"time":{"created":1797929928852},"text":"Empty the obsidian drawer.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf9899d001TwKwRKUGHMZ4Mt','ses_d63067f7effezQ8CRUfw6KFFbM','assistant',7,1797929929123,1797929929406,'{"time":{"created":1797929929123,"firstToken":1797929929271,"streamed":1797929929356,"completed":1797929929406},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001214,"tokens":{"input":898,"output":141,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf98bd600152OJnEXDb5419p','ses_d63067f7effezQ8CRUfw6KFFbM','assistant',17,1797929929702,1797929929740,'{"time":{"created":1797929929702,"firstToken":1797929929722,"streamed":1797929929735,"completed":1797929929739},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001217,"tokens":{"input":899,"output":142,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf98c3c001VLClqhs12Ec26L','ses_d63067f7effezQ8CRUfw6KFFbM','idle',23,1797929929788,1797929929801,'{"time":{"created":1797929929788},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf99899001lHHfC9TugmGCD4','ses_d63066815ffe1giPJxqv791rMQ','user',4,1797929933902,1797929933902,'{"time":{"created":1797929933902},"text":"Start the tamarind timer.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf99c65001Xgp22DHbzHydH0','ses_d63066815ffe1giPJxqv791rMQ','assistant',7,1797929933930,1797929936048,'{"time":{"created":1797929933930,"firstToken":1797929933995,"streamed":1797929934197,"completed":1797929936047},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.000923,"tokens":{"input":801,"output":44,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9adec00139II4wX6c4edl7','ses_d63066815ffe1giPJxqv791rMQ','user',20,1797929939468,1797929939469,'{"time":{"created":1797929939468},"text":"Did the sesame finish?","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf9b228001M4shbSu0lpkDWL','ses_d63066815ffe1giPJxqv791rMQ','assistant',21,1797929939504,1797929939619,'{"time":{"created":1797929939504,"firstToken":1797929939587,"streamed":1797929939599,"completed":1797929939616},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000926,"tokens":{"input":802,"output":45,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9b3a1001bpWvJ069F3Ld1t','ses_d63066815ffe1giPJxqv791rMQ','idle',27,1797929939873,1797929939877,'{"time":{"created":1797929939873},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf9c60f001a7E1iyopGIxpth','ses_d63063c5effeOVFwV8837o355h','user',4,1797929945430,1797929945431,'{"time":{"created":1797929945430},"text":"Send the zeppelin report.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf9c9d80017s2OkaWTAgSStp','ses_d63063c5effeOVFwV8837o355h','assistant',7,1797929945565,1797929945900,'{"time":{"created":1797929945565,"completed":1797929945899},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"error","error":{"type":"provider.invalid-request","message":"invented rejection zeppelin","status":400,"response":{"body":"{\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"code\": 400, \"status\": \"INVALID_ARGUMENT\", \"message\": \"invented rejection zeppelin\"}}"}}}');
INSERT INTO "session_message" VALUES('msg_29cf9cb2e001RFKt7MI08r8xpg','ses_d63063c5effeOVFwV8837o355h','idle',9,1797929945902,1797929945902,'{"time":{"created":1797929945902},"outcome":"failed","error":{"type":"provider.invalid-request","message":"invented rejection zeppelin","status":400,"response":{"body":"{\"type\": \"error\", \"error\": {\"type\": \"invalid_request_error\", \"code\": 400, \"status\": \"INVALID_ARGUMENT\", \"message\": \"invented rejection zeppelin\"}}"}}}');
INSERT INTO "session_message" VALUES('msg_29cf9d834001rAxergCFxJWC2a','ses_d63063c5effeOVFwV8837o355h','user',12,1797929951563,1797929951564,'{"time":{"created":1797929951563},"text":"File the saffron note.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf9e152001c2dtMqFm7unN60','ses_d63063c5effeOVFwV8837o355h','assistant',13,1797929953261,1797929953273,'{"time":{"created":1797929953261,"firstToken":1797929953268,"streamed":1797929953273,"completed":1797929953273},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000938,"tokens":{"input":806,"output":49,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9e7fc001ZJj2gx4p9QMl55','ses_d63063c5effeOVFwV8837o355h','idle',21,1797929953276,1797929953277,'{"time":{"created":1797929953276},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf9f35a0017Q8QHH4K4dC4v6','ses_d63060cc9ffeK2dHiYib5b2oXy','user',4,1797929956809,1797929956810,'{"time":{"created":1797929956809},"text":"Ask a helper about the persimmon stock.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cf9f5df001IHB4QC5Vdq1mjy','ses_d63060cc9ffeK2dHiYib5b2oXy','assistant',7,1797929956834,1797929956905,'{"time":{"created":1797929956834,"firstToken":1797929956862,"streamed":1797929956873,"completed":1797929956904},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.000944,"tokens":{"input":808,"output":51,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9f6200024X6LKsyNzTS6qP','ses_d630609f0ffeydRS5sCbsnjwxW','user',4,1797929957051,1797929957052,'{"time":{"created":1797929957051},"text":"Invented subagent preamble.\nhelper errand: tally the persimmon crates with one command"}');
INSERT INTO "session_message" VALUES('msg_29cf9f634001TU8BAUNgG2ldRF','ses_d63060cc9ffeK2dHiYib5b2oXy','assistant',17,1797929956922,1797929957108,'{"time":{"created":1797929956922,"firstToken":1797929957084,"streamed":1797929957100,"completed":1797929957105},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000947,"tokens":{"input":809,"output":52,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9f6fc0018ithjykEPw6pf6','ses_d63060cc9ffeK2dHiYib5b2oXy','idle',23,1797929957116,1797929957117,'{"time":{"created":1797929957116},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf9f6c3001V19OVnwy2hKabR','ses_d630609f0ffeydRS5sCbsnjwxW','assistant',5,1797929957063,1797929957662,'{"time":{"created":1797929957063,"firstToken":1797929957127,"streamed":1797929957161,"completed":1797929957658},"agent":"general","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.00095,"tokens":{"input":810,"output":53,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9f97f0010rTVXRd63gxsXK','ses_d630609f0ffeydRS5sCbsnjwxW','assistant',15,1797929957767,1797929957860,'{"time":{"created":1797929957767,"firstToken":1797929957827,"streamed":1797929957851,"completed":1797929957859},"agent":"general","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000953,"tokens":{"input":811,"output":54,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9f9ed001vJgZ1JQYeb595R','ses_d630609f0ffeydRS5sCbsnjwxW','idle',21,1797929957869,1797929957870,'{"time":{"created":1797929957869},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cf9f623001wCn6DaNqDvVqTG','ses_d63060cc9ffeK2dHiYib5b2oXy','synthetic',26,1797929958348,1797929958348,'{"metadata":{"source":"subagent","childID":"ses_d630609f0ffeydRS5sCbsnjwxW","agent":"General","state":"completed"},"time":{"created":1797929958348},"text":"<background-result kind=\"subagent\" sessionID=\"ses_d630609f0ffeydRS5sCbsnjwxW\" state=\"completed\" description=\"invented crate counter\">\nTwelve crates.\n</background-result>","description":"invented crate counter"}');
INSERT INTO "session_message" VALUES('msg_29cf9fc52001ko5Y17BlNFuhdi','ses_d63060cc9ffeK2dHiYib5b2oXy','assistant',27,1797929958491,1797929958735,'{"time":{"created":1797929958491,"firstToken":1797929958731,"streamed":1797929958735,"completed":1797929958735},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000956,"tokens":{"input":812,"output":55,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cf9fd52001EHR1sIvpsQLw1e','ses_d63060cc9ffeK2dHiYib5b2oXy','idle',33,1797929958738,1797929958738,'{"time":{"created":1797929958738},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa059f001pGRBH6ZyUEMjXN','ses_d6305faf7ffeSesKywN2EmgJK8','user',4,1797929960933,1797929960933,'{"time":{"created":1797929960933},"text":"Over the wire: sort the lychee crates.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa05f1001cS6tubxHpNG6VH','ses_d6305faf7ffeSesKywN2EmgJK8','assistant',7,1797929960952,1797929961260,'{"time":{"created":1797929960952,"firstToken":1797929960983,"streamed":1797929960988,"completed":1797929961259},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.000962,"tokens":{"input":814,"output":57,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa073e001ITu6eV5EEa4zp8','ses_d6305faf7ffeSesKywN2EmgJK8','assistant',17,1797929961291,1797929961337,'{"time":{"created":1797929961291,"firstToken":1797929961318,"streamed":1797929961335,"completed":1797929961336},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000965,"tokens":{"input":815,"output":58,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa077e001yHypra8RGhq5q2','ses_d6305faf7ffeSesKywN2EmgJK8','idle',23,1797929961342,1797929961343,'{"time":{"created":1797929961342},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa078f001IkGzyOhFVwHlwo','ses_d6305faf7ffeSesKywN2EmgJK8','user',26,1797929961380,1797929961381,'{"time":{"created":1797929961380},"text":"Now clear the rambutan crate.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa07b3001FhW10MA0jMdhFH','ses_d6305faf7ffeSesKywN2EmgJK8','assistant',27,1797929961411,1797929961467,'{"time":{"created":1797929961411,"firstToken":1797929961435,"streamed":1797929961455,"completed":1797929961466},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"error","rawFinish":"tool_calls","cost":0.000968,"tokens":{"input":816,"output":59,"reasoning":7,"cache":{"read":200,"write":0}},"error":{"type":"aborted","message":"Step interrupted"}}');
INSERT INTO "session_message" VALUES('msg_29cfa07fe001HGrW4NwQkk9ML5','ses_d6305faf7ffeSesKywN2EmgJK8','idle',37,1797929961470,1797929961472,'{"time":{"created":1797929961470},"outcome":"interrupted"}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_4','ses_d6305e674ffeqyL45Qke0D0a7l','user',4,1797929900303,1797929900308,'{"time":{"created":1797929900303},"text":"Check the kumquat pantry list.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_7','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',7,1797929900571,1797929901315,'{"time":{"created":1797929900571,"firstToken":1797929900675,"streamed":1797929900724,"completed":1797929901314},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001181,"tokens":{"input":887,"output":130,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_19','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',19,1797929901357,1797929901633,'{"time":{"created":1797929901357,"firstToken":1797929901377,"streamed":1797929901383,"completed":1797929901632},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001184,"tokens":{"input":888,"output":131,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_33','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',33,1797929901651,1797929901691,'{"time":{"created":1797929901651,"firstToken":1797929901659,"streamed":1797929901681,"completed":1797929901691},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001187,"tokens":{"input":889,"output":132,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_43','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',43,1797929901700,1797929901997,'{"time":{"created":1797929901700,"firstToken":1797929901711,"streamed":1797929901717,"completed":1797929901996},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.00119,"tokens":{"input":890,"output":133,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_53','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',53,1797929902029,1797929902052,'{"time":{"created":1797929902029,"firstToken":1797929902049,"streamed":1797929902051,"completed":1797929902051},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001193,"tokens":{"input":891,"output":134,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_59','ses_d6305e674ffeqyL45Qke0D0a7l','idle',59,1797929902062,1797929902064,'{"time":{"created":1797929902062},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_62','ses_d6305e674ffeqyL45Qke0D0a7l','user',62,1797929907568,1797929907569,'{"time":{"created":1797929907568},"text":"Now ripen the marzipan in the background.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_63','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',63,1797929907703,1797929908355,'{"time":{"created":1797929907703,"firstToken":1797929907778,"streamed":1797929907844,"completed":1797929908354},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"tool-calls","rawFinish":"tool_calls","cost":0.001196,"tokens":{"input":892,"output":135,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_73','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',73,1797929908399,1797929908484,'{"time":{"created":1797929908399,"firstToken":1797929908453,"streamed":1797929908471,"completed":1797929908483},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001199,"tokens":{"input":893,"output":136,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_79','ses_d6305e674ffeqyL45Qke0D0a7l','idle',79,1797929908490,1797929908491,'{"time":{"created":1797929908490},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_82','ses_d6305e674ffeqyL45Qke0D0a7l','synthetic',82,1797929910381,1797929910382,'{"metadata":{"source":"shell","shellID":"sh_29cf936ee001gwJDV6ULYKFDdu","jobID":"sh_29cf936ee001gwJDV6ULYKFDdu","state":"completed","truncated":false,"exit":0,"outputLength":13},"time":{"created":1797929910381},"text":"<background-result kind=\"shell\" id=\"sh_29cf936ee001gwJDV6ULYKFDdu\" state=\"completed\" command=\"sleep 2; echo quince-ready\">\nquince-ready\n\n</background-result>","description":"sleep 2; echo quince-ready"}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_83','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',83,1797929910389,1797929910414,'{"time":{"created":1797929910389,"firstToken":1797929910403,"streamed":1797929910412,"completed":1797929910414},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001202,"tokens":{"input":894,"output":137,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_89','ses_d6305e674ffeqyL45Qke0D0a7l','idle',89,1797929910417,1797929910417,'{"time":{"created":1797929910417},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_96','ses_d6305e674ffeqyL45Qke0D0a7l','compaction',96,1797929921805,1797929922374,'{"time":{"created":1797929921805},"status":"completed","reason":"manual","model":{"id":"fake","providerID":"fake"},"summary":"## Objective\n- Invented summary: check the pantry and ripen the marzipan.\n\n## Requirements\n- (none)\n\n## Decisions\n- (none)\n\n## Work State\n### Completed\n- The pantry check.\n\n### Active\n- (none)\n\n### Blocked\n- (none)\n\n## Next Move\n1. (none)\n\n## Relevant Files\n- (none)","cost":0.001205,"tokens":{"input":895,"output":138,"reasoning":7,"cache":{"read":200,"write":0}},"metadata":{"keepID":"msg_29cfa1d000014GVehYLxPM1K2h_62"}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_99','ses_d6305e674ffeqyL45Qke0D0a7l','user',99,1797929922384,1797929922384,'{"time":{"created":1797929922384},"text":"Note the after-summary lemon.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_100','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',100,1797929922481,1797929922605,'{"time":{"created":1797929922481,"firstToken":1797929922588,"streamed":1797929922600,"completed":1797929922604},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.001208,"tokens":{"input":896,"output":139,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_106','ses_d6305e674ffeqyL45Qke0D0a7l','idle',106,1797929922611,1797929922612,'{"time":{"created":1797929922611},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_fork_notice_ses_d6305e674ffeqyL45Qke0D0a7l','ses_d6305e674ffeqyL45Qke0D0a7l','synthetic',110,1797929968842,1797929968842,'{"time":{"created":1797929968842},"text":"<fork-notice>\nInvented fork notice.\n</fork-notice>","description":"Fork notice"}');
INSERT INTO "session_message" VALUES('msg_29cfa246c0018IJ7VWNF2cuTTX','ses_d6305e674ffeqyL45Qke0D0a7l','user',111,1797929968843,1797929968843,'{"time":{"created":1797929968843},"text":"In this branch, note the durian.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa24d4001SSu78CZdcrStkK','ses_d6305e674ffeqyL45Qke0D0a7l','assistant',112,1797929968931,1797929969036,'{"time":{"created":1797929968931,"firstToken":1797929969001,"streamed":1797929969033,"completed":1797929969035},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000971,"tokens":{"input":817,"output":60,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa25910010UuOWh6q8Co45n','ses_d6305e674ffeqyL45Qke0D0a7l','idle',118,1797929969041,1797929969041,'{"time":{"created":1797929969041},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa40d5001PVTgKqBtp4wE2q','ses_d6305c88affein9Y4iqKKAWRDd','user',4,1797929977072,1797929977072,'{"time":{"created":1797929977072},"text":"Count the guava baskets.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa450a001S52BA104YSywbo','ses_d6305c88affein9Y4iqKKAWRDd','assistant',7,1797929977103,1797929977339,'{"time":{"created":1797929977103,"firstToken":1797929977327,"streamed":1797929977335,"completed":1797929977338},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000977,"tokens":{"input":819,"output":62,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa45fd001yphr0fy15sV2bc','ses_d6305c88affein9Y4iqKKAWRDd','idle',13,1797929977341,1797929977342,'{"time":{"created":1797929977341},"outcome":"succeeded"}');
INSERT INTO "session_message" VALUES('msg_29cfa7916001n0ugxG5ZOZgwTt','ses_d6305c88affein9Y4iqKKAWRDd','user',38,1797929992806,1797929992807,'{"time":{"created":1797929992806},"text":"Record the mango weight instead.","files":[]}');
INSERT INTO "session_message" VALUES('msg_29cfa82a3001cdpGbsL9Lpl73g','ses_d6305c88affein9Y4iqKKAWRDd','assistant',39,1797929992871,1797929992950,'{"time":{"created":1797929992871,"firstToken":1797929992922,"streamed":1797929992941,"completed":1797929992949},"agent":"build","model":{"id":"fake","providerID":"fake"},"content":[],"finish":"stop","rawFinish":"stop","cost":0.000986,"tokens":{"input":822,"output":65,"reasoning":7,"cache":{"read":200,"write":0}}}');
INSERT INTO "session_message" VALUES('msg_29cfa8302001EqqavxDQ2ymhNx','ses_d6305c88affein9Y4iqKKAWRDd','idle',45,1797929992962,1797929992963,'{"time":{"created":1797929992962},"outcome":"succeeded"}');
CREATE TABLE `session_part` (
          `message_id` text NOT NULL,
          `session_id` text NOT NULL,
          `ordinal` integer NOT NULL,
          `type` text NOT NULL,
          `call_id` text,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          `data` text NOT NULL,
          CONSTRAINT `session_part_pk` PRIMARY KEY(`message_id`, `ordinal`),
          CONSTRAINT `fk_session_part_message_id_session_message_id_fk` FOREIGN KEY (`message_id`) REFERENCES `session_message`(`id`) ON DELETE CASCADE,
          CONSTRAINT `fk_session_part_session_id_session_v2_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session_v2`(`id`) ON DELETE CASCADE
        );
INSERT INTO "session_part" VALUES('msg_29cf91a13001NY3N7VbFXV0eo3','ses_d6306ee2bffeisP70mWGicKTtK',0,'reasoning',NULL,1797929900678,1797929900710,'{"type":"reasoning","text":"Plan the pantry check.","native":{"reasoningField":"reasoning_content"},"time":{"created":1797929900678,"completed":1797929900710}}');
INSERT INTO "session_part" VALUES('msg_29cf91a13001NY3N7VbFXV0eo3','ses_d6306ee2bffeisP70mWGicKTtK',1,'text',NULL,1797929900681,1797929900720,'{"type":"text","text":"Listing the pantry."}');
INSERT INTO "session_part" VALUES('msg_29cf91a13001NY3N7VbFXV0eo3','ses_d6306ee2bffeisP70mWGicKTtK',2,'tool','call_929887_0',1797929900683,1797929901307,'{"type":"tool","id":"call_929887_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"printf ''kumquat\\nfig\\n''"},"content":[{"type":"text","text":"kumquat\nfig\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1797929900683,"ran":1797929900716,"completed":1797929901307}}');
INSERT INTO "session_part" VALUES('msg_29cf91d250011ShlVhpX5aab4B','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929901378,1797929901382,'{"type":"text","text":"Two things at once."}');
INSERT INTO "session_part" VALUES('msg_29cf91d250011ShlVhpX5aab4B','ses_d6306ee2bffeisP70mWGicKTtK',1,'tool','call_929888_0',1797929901378,1797929901630,'{"type":"tool","id":"call_929888_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"echo missing-jar >&2; exit 3"},"content":[{"type":"text","text":"missing-jar\n"},{"type":"text","text":"Exit code: 3"}],"metadata":{"status":"completed","truncated":false,"exit":3}},"time":{"created":1797929901378,"ran":1797929901381,"completed":1797929901630}}');
INSERT INTO "session_part" VALUES('msg_29cf91d250011ShlVhpX5aab4B','ses_d6306ee2bffeisP70mWGicKTtK',2,'tool','call_929888_1',1797929901379,1797929901405,'{"type":"tool","id":"call_929888_1","name":"read","executed":false,"state":{"status":"completed","input":{"path":"/Users/dev/demo/note.txt"},"content":[{"type":"text","text":"Read file /Users/dev/demo/note.txt, lines 1-1\n1: apples: 3"}],"metadata":{"truncated":false}},"time":{"created":1797929901379,"ran":1797929901382,"completed":1797929901405}}');
INSERT INTO "session_part" VALUES('msg_29cf91e46001dE1aHcmIk2Y02b','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929901661,1797929901680,'{"type":"text","text":"Updating the count."}');
INSERT INTO "session_part" VALUES('msg_29cf91e46001dE1aHcmIk2Y02b','ses_d6306ee2bffeisP70mWGicKTtK',1,'tool','call_929889_0',1797929901665,1797929901687,'{"type":"tool","id":"call_929889_0","name":"edit","executed":false,"state":{"status":"completed","input":{"path":"/Users/dev/demo/note.txt","oldString":"apples: 3","newString":"apples: 4"},"content":[{"type":"text","text":"Edited note.txt (1 replacement)"}],"metadata":{"files":[{"file":"note.txt","patch":"Index: note.txt\n===================================================================\n--- note.txt\n+++ note.txt\n@@ -1,1 +1,1 @@\n-apples: 3\n+apples: 4\n","status":"modified","additions":1,"deletions":1}],"truncated":false}},"time":{"created":1797929901665,"ran":1797929901676,"completed":1797929901687}}');
INSERT INTO "session_part" VALUES('msg_29cf91e810011k1W4sDoix6csh','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929901712,1797929901716,'{"type":"text","text":"Reading the label."}');
INSERT INTO "session_part" VALUES('msg_29cf91e810011k1W4sDoix6csh','ses_d6306ee2bffeisP70mWGicKTtK',1,'tool','call_929890_0',1797929901713,1797929901993,'{"type":"tool","id":"call_929890_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"cat fake-token.txt"},"content":[{"type":"text","text":"ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1797929901713,"ran":1797929901716,"completed":1797929901993}}');
INSERT INTO "session_part" VALUES('msg_29cf91fc2001BoJrT0jD42t62F','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929902049,1797929902050,'{"type":"text","text":"Pantry checked; one command exited 3."}');
INSERT INTO "session_part" VALUES('msg_29cf935d2001Mv0hbFefUdnaNe','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929907785,1797929907832,'{"type":"text","text":"Starting it in the background."}');
INSERT INTO "session_part" VALUES('msg_29cf935d2001Mv0hbFefUdnaNe','ses_d6306ee2bffeisP70mWGicKTtK',1,'tool','call_929892_0',1797929907796,1797929908347,'{"type":"tool","id":"call_929892_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"sleep 2; echo quince-ready","background":true},"content":[{"type":"text","text":"Command moved to the background (shell ID: sh_29cf936ee001gwJDV6ULYKFDdu).\nPID: 98255\nOutput is streaming to: /Users/dev/.local/share/opencode/shell/742001e4875b3aa280f6f3ef768844eca822c540/sh_29cf936ee001gwJDV6ULYKFDdu.out"},{"type":"text","text":"Invented advice about a background command."}],"metadata":{"status":"running","truncated":false,"shellID":"sh_29cf936ee001gwJDV6ULYKFDdu","pid":98255}},"time":{"created":1797929907796,"ran":1797929907819,"completed":1797929908347}}');
INSERT INTO "session_part" VALUES('msg_29cf93896001awvT8eTglJXRoT','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929908459,1797929908462,'{"type":"text","text":"Waiting for the background command."}');
INSERT INTO "session_part" VALUES('msg_29cf94072001iW9lwgCkCPKnE8','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929910404,1797929910410,'{"type":"text","text":"The quince is ready."}');
INSERT INTO "session_part" VALUES('msg_29cf96f5c001R4LT2WxHP8Al0u','ses_d6306ee2bffeisP70mWGicKTtK',0,'text',NULL,1797929922593,1797929922598,'{"type":"text","text":"Lemon noted after the summary."}');
INSERT INTO "session_part" VALUES('msg_29cf9899d001TwKwRKUGHMZ4Mt','ses_d63067f7effezQ8CRUfw6KFFbM',0,'text',NULL,1797929929278,1797929929353,'{"type":"text","text":"Clearing the drawer."}');
INSERT INTO "session_part" VALUES('msg_29cf9899d001TwKwRKUGHMZ4Mt','ses_d63067f7effezQ8CRUfw6KFFbM',1,'tool','call_929898_0',1797929929279,1797929929402,'{"type":"tool","id":"call_929898_0","name":"shell","executed":false,"state":{"status":"error","input":{"command":"rm -r obsidian-drawer"},"error":{"type":"permission.rejected","message":"This non-interactive run cannot ask the user for permission, so the request was rejected. Continue without this action."}},"time":{"created":1797929929279,"ran":1797929929350,"completed":1797929929402}}');
INSERT INTO "session_part" VALUES('msg_29cf98bd600152OJnEXDb5419p','ses_d63067f7effezQ8CRUfw6KFFbM',0,'text',NULL,1797929929727,1797929929731,'{"type":"text","text":"Understood, the drawer stays."}');
INSERT INTO "session_part" VALUES('msg_29cf99c65001Xgp22DHbzHydH0','ses_d63066815ffe1giPJxqv791rMQ',0,'text',NULL,1797929934158,1797929934193,'{"type":"text","text":"Starting the timer."}');
INSERT INTO "session_part" VALUES('msg_29cf99c65001Xgp22DHbzHydH0','ses_d63066815ffe1giPJxqv791rMQ',1,'tool','call_929901_0',1797929934173,1797929936044,'{"type":"tool","id":"call_929901_0","name":"shell","executed":false,"state":{"status":"error","input":{"command":"echo timer-on; echo x > cut-started.txt; sleep 45; echo never"},"error":{"type":"unknown","message":"Unable to execute command: echo timer-on; echo x > cut-started.txt; sleep 45; echo never"},"metadata":{"shellID":"sh_29cf99d7e001yyly11SwkqL6L9"}},"time":{"created":1797929934173,"ran":1797929934188,"completed":1797929936044}}');
INSERT INTO "session_part" VALUES('msg_29cf9b228001M4shbSu0lpkDWL','ses_d63066815ffe1giPJxqv791rMQ',0,'text',NULL,1797929939589,1797929939593,'{"type":"text","text":"The tamarind timer did not finish."}');
INSERT INTO "session_part" VALUES('msg_29cf9e152001c2dtMqFm7unN60','ses_d63063c5effeOVFwV8837o355h',0,'text',NULL,1797929953269,1797929953271,'{"type":"text","text":"Saffron noted after a retry."}');
INSERT INTO "session_part" VALUES('msg_29cf9f5df001IHB4QC5Vdq1mjy','ses_d63060cc9ffeK2dHiYib5b2oXy',0,'text',NULL,1797929956863,1797929956869,'{"type":"text","text":"Asking a helper."}');
INSERT INTO "session_part" VALUES('msg_29cf9f5df001IHB4QC5Vdq1mjy','ses_d63060cc9ffeK2dHiYib5b2oXy',1,'tool','call_929908_0',1797929956864,1797929956901,'{"type":"tool","id":"call_929908_0","name":"subagent","executed":false,"state":{"status":"completed","input":{"agent":"general","description":"invented crate counter","prompt":"helper errand: tally the persimmon crates with one command"},"content":[{"type":"text","text":"The subagent is working in the background (sessionID: ses_d630609f0ffeydRS5sCbsnjwxW). Invented advice about a subagent."}],"metadata":{"sessionID":"ses_d630609f0ffeydRS5sCbsnjwxW","status":"running","truncated":false}},"time":{"created":1797929956864,"ran":1797929956867,"completed":1797929956901}}');
INSERT INTO "session_part" VALUES('msg_29cf9f634001TU8BAUNgG2ldRF','ses_d63060cc9ffeK2dHiYib5b2oXy',0,'text',NULL,1797929957085,1797929957091,'{"type":"text","text":"The helper is working."}');
INSERT INTO "session_part" VALUES('msg_29cf9f6c3001V19OVnwy2hKabR','ses_d630609f0ffeydRS5sCbsnjwxW',0,'text',NULL,1797929957128,1797929957148,'{"type":"text","text":"Counting."}');
INSERT INTO "session_part" VALUES('msg_29cf9f6c3001V19OVnwy2hKabR','ses_d630609f0ffeydRS5sCbsnjwxW',1,'tool','call_929910_0',1797929957131,1797929957646,'{"type":"tool","id":"call_929910_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"echo 12 persimmon crates"},"content":[{"type":"text","text":"12 persimmon crates\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1797929957131,"ran":1797929957145,"completed":1797929957646}}');
INSERT INTO "session_part" VALUES('msg_29cf9f97f0010rTVXRd63gxsXK','ses_d630609f0ffeydRS5sCbsnjwxW',0,'text',NULL,1797929957836,1797929957845,'{"type":"text","text":"Twelve crates."}');
INSERT INTO "session_part" VALUES('msg_29cf9fc52001ko5Y17BlNFuhdi','ses_d63060cc9ffeK2dHiYib5b2oXy',0,'text',NULL,1797929958732,1797929958734,'{"type":"text","text":"The helper counted twelve."}');
INSERT INTO "session_part" VALUES('msg_29cfa05f1001cS6tubxHpNG6VH','ses_d6305faf7ffeSesKywN2EmgJK8',0,'text',NULL,1797929960984,1797929960988,'{"type":"text","text":"Sorting."}');
INSERT INTO "session_part" VALUES('msg_29cfa05f1001cS6tubxHpNG6VH','ses_d6305faf7ffeSesKywN2EmgJK8',1,'tool','call_929914_0',1797929960985,1797929961255,'{"type":"tool","id":"call_929914_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"echo lychee-sorted"},"content":[{"type":"text","text":"lychee-sorted\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1797929960985,"ran":1797929960987,"completed":1797929961255}}');
INSERT INTO "session_part" VALUES('msg_29cfa073e001ITu6eV5EEa4zp8','ses_d6305faf7ffeSesKywN2EmgJK8',0,'text',NULL,1797929961319,1797929961331,'{"type":"text","text":"Lychee crates sorted."}');
INSERT INTO "session_part" VALUES('msg_29cfa07b3001FhW10MA0jMdhFH','ses_d6305faf7ffeSesKywN2EmgJK8',0,'text',NULL,1797929961442,1797929961452,'{"type":"text","text":"Removing the old crate."}');
INSERT INTO "session_part" VALUES('msg_29cfa07b3001FhW10MA0jMdhFH','ses_d6305faf7ffeSesKywN2EmgJK8',1,'tool','call_929916_0',1797929961446,1797929961464,'{"type":"tool","id":"call_929916_0","name":"shell","executed":false,"state":{"status":"error","input":{"command":"rm -r rambutan-crate"},"error":{"type":"aborted","message":"The user declined this tool call"}},"time":{"created":1797929961446,"ran":1797929961451,"completed":1797929961464}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_7','ses_d6305e674ffeqyL45Qke0D0a7l',0,'reasoning',NULL,1797929900678,1797929900710,'{"type":"reasoning","text":"Plan the pantry check.","native":{"reasoningField":"reasoning_content"},"time":{"created":1797929900678,"completed":1797929900710}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_7','ses_d6305e674ffeqyL45Qke0D0a7l',1,'text',NULL,1797929900681,1797929900720,'{"type":"text","text":"Listing the pantry."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_7','ses_d6305e674ffeqyL45Qke0D0a7l',2,'tool','call_929887_0',1797929900683,1797929901307,'{"type":"tool","id":"call_929887_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"printf ''kumquat\\nfig\\n''"},"content":[{"type":"text","text":"kumquat\nfig\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1797929900683,"ran":1797929900716,"completed":1797929901307}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_19','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929901378,1797929901382,'{"type":"text","text":"Two things at once."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_19','ses_d6305e674ffeqyL45Qke0D0a7l',1,'tool','call_929888_0',1797929901378,1797929901630,'{"type":"tool","id":"call_929888_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"echo missing-jar >&2; exit 3"},"content":[{"type":"text","text":"missing-jar\n"},{"type":"text","text":"Exit code: 3"}],"metadata":{"status":"completed","truncated":false,"exit":3}},"time":{"created":1797929901378,"ran":1797929901381,"completed":1797929901630}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_19','ses_d6305e674ffeqyL45Qke0D0a7l',2,'tool','call_929888_1',1797929901379,1797929901405,'{"type":"tool","id":"call_929888_1","name":"read","executed":false,"state":{"status":"completed","input":{"path":"/Users/dev/demo/note.txt"},"content":[{"type":"text","text":"Read file /Users/dev/demo/note.txt, lines 1-1\n1: apples: 3"}],"metadata":{"truncated":false}},"time":{"created":1797929901379,"ran":1797929901382,"completed":1797929901405}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_33','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929901661,1797929901680,'{"type":"text","text":"Updating the count."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_33','ses_d6305e674ffeqyL45Qke0D0a7l',1,'tool','call_929889_0',1797929901665,1797929901687,'{"type":"tool","id":"call_929889_0","name":"edit","executed":false,"state":{"status":"completed","input":{"path":"/Users/dev/demo/note.txt","oldString":"apples: 3","newString":"apples: 4"},"content":[{"type":"text","text":"Edited note.txt (1 replacement)"}],"metadata":{"files":[{"file":"note.txt","patch":"Index: note.txt\n===================================================================\n--- note.txt\n+++ note.txt\n@@ -1,1 +1,1 @@\n-apples: 3\n+apples: 4\n","status":"modified","additions":1,"deletions":1}],"truncated":false}},"time":{"created":1797929901665,"ran":1797929901676,"completed":1797929901687}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_43','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929901712,1797929901716,'{"type":"text","text":"Reading the label."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_43','ses_d6305e674ffeqyL45Qke0D0a7l',1,'tool','call_929890_0',1797929901713,1797929901993,'{"type":"tool","id":"call_929890_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"cat fake-token.txt"},"content":[{"type":"text","text":"ghp_aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n"}],"metadata":{"status":"completed","truncated":false,"exit":0}},"time":{"created":1797929901713,"ran":1797929901716,"completed":1797929901993}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_53','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929902049,1797929902050,'{"type":"text","text":"Pantry checked; one command exited 3."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_63','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929907785,1797929907832,'{"type":"text","text":"Starting it in the background."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_63','ses_d6305e674ffeqyL45Qke0D0a7l',1,'tool','call_929892_0',1797929907796,1797929908347,'{"type":"tool","id":"call_929892_0","name":"shell","executed":false,"state":{"status":"completed","input":{"command":"sleep 2; echo quince-ready","background":true},"content":[{"type":"text","text":"Command moved to the background (shell ID: sh_29cf936ee001gwJDV6ULYKFDdu).\nPID: 98255\nOutput is streaming to: /Users/dev/.local/share/opencode/shell/742001e4875b3aa280f6f3ef768844eca822c540/sh_29cf936ee001gwJDV6ULYKFDdu.out"},{"type":"text","text":"Invented advice about a background command."}],"metadata":{"status":"running","truncated":false,"shellID":"sh_29cf936ee001gwJDV6ULYKFDdu","pid":98255}},"time":{"created":1797929907796,"ran":1797929907819,"completed":1797929908347}}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_73','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929908459,1797929908462,'{"type":"text","text":"Waiting for the background command."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_83','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929910404,1797929910410,'{"type":"text","text":"The quince is ready."}');
INSERT INTO "session_part" VALUES('msg_29cfa1d000014GVehYLxPM1K2h_100','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929922593,1797929922598,'{"type":"text","text":"Lemon noted after the summary."}');
INSERT INTO "session_part" VALUES('msg_29cfa24d4001SSu78CZdcrStkK','ses_d6305e674ffeqyL45Qke0D0a7l',0,'text',NULL,1797929969021,1797929969029,'{"type":"text","text":"Durian noted in the fork."}');
INSERT INTO "session_part" VALUES('msg_29cfa450a001S52BA104YSywbo','ses_d6305c88affein9Y4iqKKAWRDd',0,'text',NULL,1797929977330,1797929977332,'{"type":"text","text":"Guava counted."}');
INSERT INTO "session_part" VALUES('msg_29cfa82a3001cdpGbsL9Lpl73g','ses_d6305c88affein9Y4iqKKAWRDd',0,'text',NULL,1797929992929,1797929992934,'{"type":"text","text":"Mango recorded."}');
CREATE TABLE `session_share` (
          `session_id` text PRIMARY KEY,
          `id` text NOT NULL,
          `secret` text NOT NULL,
          `url` text NOT NULL,
          `time_created` integer NOT NULL,
          `time_updated` integer NOT NULL,
          CONSTRAINT `fk_session_share_session_id_session_id_fk` FOREIGN KEY (`session_id`) REFERENCES `session`(`id`) ON DELETE CASCADE
        );
CREATE TABLE `session_v2` (
          `id` text PRIMARY KEY,
          `project_id` text NOT NULL,
          `workspace_id` text,
          `parent_id` text,
          `fork_session_id` text,
          `fork_boundary` text,
          `slug` text NOT NULL,
          `directory` text NOT NULL,
          `path` text,
          `title` text,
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
          `time_suspended` integer, `resume_attempts` integer DEFAULT 0 NOT NULL, `time_idle` integer, `time_viewed` integer, `idle_outcome` text, `time_busy` integer,
          CONSTRAINT `fk_session_v2_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
INSERT INTO "session_v2" VALUES('ses_d630726dfffeSXTqZ1byimIgZ9','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'gentle-river','/Users/dev/demo','','Invented session title','1.19.6',NULL,0,0,0,NULL,NULL,0.002329,1763,249,14,400,0,NULL,NULL,'build','{"id":"fake","providerID":"fake","variant":"default"}',1797929883936,1797929891096,NULL,NULL,NULL,0,NULL,NULL,NULL,NULL);
INSERT INTO "session_v2" VALUES('ses_d6306ee2bffeisP70mWGicKTtK','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'quick-circuit','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.013123000000000001,9801,1474,77,2200,0,NULL,NULL,NULL,NULL,1797929898718,1797929922604,NULL,NULL,NULL,0,1797929922611,NULL,'succeeded',1797929921801);
INSERT INTO "session_v2" VALUES('ses_d63067f7effezQ8CRUfw6KFFbM','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'silent-otter','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.0036420000000000003,2694,423,21,600,0,NULL,NULL,NULL,NULL,1797929926794,1797929929739,NULL,NULL,NULL,0,1797929929788,NULL,'succeeded',1797929928798);
INSERT INTO "session_v2" VALUES('ses_d63066815ffe1giPJxqv791rMQ','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'neon-river','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.0027689999999999998,2403,132,21,600,0,NULL,NULL,NULL,NULL,1797929932899,1797929939616,NULL,NULL,NULL,0,1797929939873,NULL,'succeeded',1797929939434);
INSERT INTO "session_v2" VALUES('ses_d63063c5effeOVFwV8837o355h','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'lucky-tiger','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.0018670000000000002,1609,95,14,400,0,NULL,NULL,NULL,NULL,1797929944004,1797929953273,NULL,NULL,NULL,0,1797929953276,NULL,'succeeded',1797929951549);
INSERT INTO "session_v2" VALUES('ses_d63060cc9ffeK2dHiYib5b2oXy','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'stellar-engine','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.0037879999999999997,3236,208,28,800,0,NULL,NULL,NULL,NULL,1797929956156,1797929958735,NULL,NULL,NULL,0,1797929958738,NULL,'succeeded',1797929958212);
INSERT INTO "session_v2" VALUES('ses_d630609f0ffeydRS5sCbsnjwxW','742001e4875b3aa280f6f3ef768844eca822c540',NULL,'ses_d63060cc9ffeK2dHiYib5b2oXy',NULL,NULL,'stellar-lagoon','/Users/dev/demo','','invented crate counter','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.001903,1621,107,14,400,0,NULL,NULL,'general',NULL,1797929956895,1797929957859,NULL,NULL,NULL,0,1797929957869,NULL,'succeeded',1797929956925);
INSERT INTO "session_v2" VALUES('ses_d6305faf7ffeSesKywN2EmgJK8','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'hidden-river','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.0038540000000000002,3258,230,28,800,0,NULL,NULL,NULL,NULL,1797929960743,1797929961466,NULL,NULL,NULL,0,1797929961470,NULL,'interrupted',1797929961367);
INSERT INTO "session_v2" VALUES('ses_d6305e674ffeqyL45Qke0D0a7l','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,'ses_d6306ee2bffeisP70mWGicKTtK','{"type":"through","messageID":"msg_29cf97033001pdVDtuLGgwDHR6"}','happy-sailor','/Users/dev/demo','','Invented session title (fork #1)','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.000971,817,60,7,200,0,NULL,NULL,NULL,NULL,1797929966848,1797929969035,NULL,NULL,NULL,0,1797929969041,NULL,'succeeded',1797929968828);
INSERT INTO "session_v2" VALUES('ses_d6305c88affein9Y4iqKKAWRDd','742001e4875b3aa280f6f3ef768844eca822c540',NULL,NULL,NULL,NULL,'tidy-engine','/Users/dev/demo','','Invented session title','2.6.4',NULL,NULL,NULL,NULL,NULL,NULL,0.0049,4100,315,35,1000,0,NULL,NULL,NULL,NULL,1797929975740,1797929992949,NULL,NULL,NULL,0,1797929992962,NULL,'succeeded',1797929992727);
CREATE TABLE `space` (
          `space` text NOT NULL,
          `key` text NOT NULL,
          `value` text,
          `revision` integer NOT NULL,
          CONSTRAINT `space_pk` PRIMARY KEY(`space`, `key`)
        );
INSERT INTO "space" VALUES('','epoch','20d552ee-a213-409b-acdc-7bf068cd336e',0);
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
CREATE TABLE "workspace" (
          `id` text PRIMARY KEY,
          `provider` text NOT NULL,
          `binding` text,
          `created_at` integer NOT NULL,
          `last_used_at` integer NOT NULL
        );
CREATE TABLE `worktree` (
          `project_id` text NOT NULL,
          `directory` text NOT NULL,
          `strategy` text,
          `time_created` integer NOT NULL,
          CONSTRAINT `worktree_pk` PRIMARY KEY(`project_id`, `directory`),
          CONSTRAINT `fk_worktree_project_id_project_id_fk` FOREIGN KEY (`project_id`) REFERENCES `project`(`id`) ON DELETE CASCADE
        );
CREATE UNIQUE INDEX `event_aggregate_seq_idx` ON `event` (`aggregate_id`,`seq`);
CREATE INDEX `event_aggregate_type_seq_idx` ON `event` (`aggregate_id`,`type`,`seq`);
CREATE UNIQUE INDEX `permission_project_action_resource_idx` ON `permission` (`project_id`,`action`,`resource`);
CREATE INDEX `message_session_time_created_id_idx` ON `message` (`session_id`,`time_created`,`id`);
CREATE INDEX `part_message_id_id_idx` ON `part` (`message_id`,`id`);
CREATE INDEX `part_session_idx` ON `part` (`session_id`);
CREATE INDEX `session_project_idx` ON `session` (`project_id`);
CREATE INDEX `session_workspace_idx` ON `session` (`workspace_id`);
CREATE INDEX `session_parent_idx` ON `session` (`parent_id`);
CREATE INDEX `todo_session_idx` ON `todo` (`session_id`);
CREATE UNIQUE INDEX `session_message_session_seq_idx` ON `session_message` (`session_id`,`seq`);
CREATE INDEX `session_message_session_type_seq_idx` ON `session_message` (`session_id`,`type`,`seq`);
CREATE INDEX `session_message_session_time_created_id_idx` ON `session_message` (`session_id`,`time_created`,`id`);
CREATE INDEX `session_message_time_created_idx` ON `session_message` (`time_created`);
CREATE INDEX `session_v2_project_idx` ON `session_v2` (`project_id`);
CREATE INDEX `session_v2_workspace_idx` ON `session_v2` (`workspace_id`);
CREATE INDEX `session_v2_time_suspended_idx` ON `session_v2` (`time_suspended`) WHERE "session_v2"."time_suspended" is not null;
CREATE INDEX `session_inbox_session_delivery_seq_idx` ON `session_inbox` (`session_id`,`delivery`,`enqueued_seq`);
CREATE UNIQUE INDEX `session_inbox_session_enqueued_seq_idx` ON `session_inbox` (`session_id`,`enqueued_seq`);
CREATE INDEX `blob_ref_hash_idx` ON `blob_ref` (`hash`);
CREATE INDEX `blob_ref_session_seq_idx` ON `blob_ref` (`session_id`,`seq`);
CREATE INDEX `session_part_session_message_idx` ON `session_part` (`session_id`,`message_id`,`ordinal`);
CREATE INDEX `job_session_idx` ON `job` (`session_id`);
CREATE INDEX `job_child_session_idx` ON `job` (`child_session_id`);
CREATE INDEX `job_id_idx` ON `job` (`id`);
CREATE INDEX `automation_project_idx` ON `automation` (`project_id`);
CREATE INDEX `automation_session_idx` ON `automation` (`session_id`);
CREATE INDEX `automation_active_idx` ON `automation` (`next_due_at`) WHERE "automation"."status" = 'active';
CREATE UNIQUE INDEX `machine_key_idx` ON `machine` (`key`);
CREATE INDEX `space_revision_idx` ON `space` (`space`,`revision`);
CREATE INDEX `space_live_idx` ON `space` (`space`,`revision`) WHERE "space"."value" is not null;
CREATE INDEX `space_tombstone_idx` ON `space` (`space`,`revision`,`value`) WHERE "space"."value" is null;
CREATE INDEX `artifact_project_idx` ON `artifact` (`project_id`,`time_updated`);
CREATE INDEX `artifact_session_idx` ON `artifact` (`session_id`);
CREATE INDEX `blob_v2_hash_idx` ON `blob_v2` (`hash`);
CREATE INDEX `blob_v2_session_idx` ON `blob_v2` (`session_id`,`time_created`) WHERE "blob_v2"."session_id" is not null;
CREATE INDEX `session_v2_parent_time_updated_idx` ON `session_v2` (`parent_id`,`time_updated`);
CREATE INDEX `codemode_repl_blob_ref_hash_idx` ON `codemode_repl_blob_ref` (`hash`);
CREATE UNIQUE INDEX `env_secret_scope_key_name_idx` ON `env_secret` (`scope_key`,`name`);
CREATE INDEX `blob_v2_session_hash_idx` ON `blob_v2` (`session_id`,`hash`);
CREATE INDEX `blob_ref_v2_blob_idx` ON `blob_ref_v2` (`blob_id`);
CREATE INDEX `blob_ref_v2_session_seq_idx` ON `blob_ref_v2` (`session_id`,`seq`);
CREATE INDEX `session_asset_session_seq_idx` ON `session_asset` (`session_id`,`seq`,`position`);
CREATE INDEX `session_asset_session_key_idx` ON `session_asset` (`session_id`,`key`);
CREATE INDEX `session_asset_blob_idx` ON `session_asset` (`blob_id`);
COMMIT;
