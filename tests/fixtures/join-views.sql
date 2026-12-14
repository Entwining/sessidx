-- Synthetic transcripts for `sql_join_views`: a call with a result in its own transcript
-- and another in a second transcript of its session, a call without a result, a result
-- without a call, copied history, a request with an unselected copy, an event without a
-- timestamp or model, and a transcript without events. Hashes are the numbers given,
-- zero-padded.
INSERT INTO files(id,path,agent,dev,inode,size,mtime,prefix_hash,prefix_len,state_json,parser)
VALUES
 (1,'/synthetic/transcript-1.jsonl','claude',0,1,0,'0','',0,'{}',1),
 (2,'/synthetic/transcript-2.jsonl','claude',0,2,0,'0','',0,'{}',1),
 (3,'/synthetic/transcript-3.jsonl','codex',0,3,0,'0','',0,'{}',1),
 (4,'/synthetic/transcript-4.jsonl','pi',0,4,0,'0','',0,'{}',1);
INSERT INTO sessions(file_id,agent,session_id,session_kind,session_kind_source,path,cwd,started_at)
SELECT id,agent,CASE WHEN id<=2 THEN 'shared-thread' ELSE 'thread-'||id END,
 'main','synthetic',path,'/synthetic','2026-10-01' FROM files;
WITH v(id,file_id,line_no,role,kind,model,tool,native,call,ok,call_event_id,canonical,call_ok,call_ok_source,ts) AS (VALUES
 (1,1,1,'user','message',NULL,NULL,1,NULL,NULL,NULL,1,NULL,NULL,'2026-10-01T00:00:01Z'),
 (2,1,2,'assistant','tool_call','model-a','Bash',NULL,1,NULL,NULL,1,1,'flag','2026-10-01T00:00:02Z'),
 (3,1,3,'user','tool_result',NULL,NULL,NULL,1,1,2,1,NULL,NULL,'2026-10-01T00:00:03Z'),
 (4,1,4,'assistant','tool_call','model-a','Read',NULL,2,NULL,NULL,1,NULL,'none','2026-10-01T00:00:04Z'),
 (5,1,5,'user','tool_result',NULL,NULL,NULL,3,0,NULL,1,NULL,NULL,'2026-10-01T00:00:05Z'),
 (6,1,6,'assistant','message','model-a',NULL,2,NULL,NULL,NULL,1,NULL,NULL,'2026-10-01T00:00:06Z'),
 (7,2,1,'user','message',NULL,NULL,1,NULL,NULL,NULL,0,NULL,NULL,'2026-10-01T00:00:01Z'),
 (8,2,2,'user','tool_result',NULL,NULL,NULL,1,1,2,1,NULL,NULL,'2026-10-01T00:01:00Z'),
 (9,2,3,'assistant','message','model-a',NULL,2,NULL,NULL,NULL,0,NULL,NULL,'2026-10-01T00:00:06Z'),
 (10,2,4,'assistant','message',NULL,NULL,3,NULL,NULL,NULL,1,NULL,NULL,NULL),
 (11,3,1,'assistant','tool_call','model-b','exec_command',NULL,4,NULL,NULL,1,0,'text','2026-10-02T00:00:01Z'),
 (12,3,2,'user','tool_result',NULL,NULL,NULL,4,0,11,1,NULL,NULL,'2026-10-02T00:00:02Z'),
 (13,3,3,'assistant','message','model-b',NULL,NULL,NULL,NULL,NULL,1,NULL,NULL,'2026-10-02T00:00:03Z'))
INSERT INTO event_rows(id,file_id,line_no,byte_off,byte_len,ordinal,raw_hash,native_id,ts,role,role_source,
 kind,kind_source,model,model_source,tool,call_id,ok,ok_source,line_role_first,canonical,call_ok,call_ok_source,
 call_event_id)
SELECT id,file_id,line_no,0,0,0,unhex(printf('%064d',id)),iif(native IS NULL,NULL,unhex(printf('%064d',native))),
 ts,role,'synthetic',kind,'synthetic',model,'synthetic',tool,iif(call IS NULL,NULL,unhex(printf('%064d',call))),
 ok,'synthetic',1,canonical,call_ok,call_ok_source,call_event_id
FROM v;
INSERT INTO event_texts(event_id,text,truncated) VALUES
 (1,'question',0),(3,'output',0),(5,'output without a call',0),(6,'answer',0),(7,'question',0),
 (8,'output in another transcript',0),(9,'answer',0),(10,'',1),(12,'failed',0),(13,'reply',0);
INSERT INTO usage_rows(event_id,file_id,ts,model,route,route_source,finished,stop_reason,selected,input,output)
VALUES
 (6,1,'2026-10-01T00:00:06Z','model-a',NULL,NULL,1,'end_turn',1,10,5),
 (9,2,'2026-10-01T00:00:06Z','model-a',NULL,NULL,1,'end_turn',0,10,5),
 (13,3,'2026-10-02T00:00:03Z','model-b','openai','session_meta.model_provider',1,NULL,1,20,7);
