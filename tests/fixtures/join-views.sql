-- Synthetic transcripts for `sql_join_views`: a call with a result in its own transcript
-- and another in a second transcript of its session, a call without a result, a result
-- without a call, copied history, command sites and denials, a request with a copy that
-- is not the first, an event without a timestamp or model, and a transcript without
-- events. IDs an agent gave are the numbers here, zero-padded.
INSERT INTO files(id,path,source,dev,inode,size,stamp,parser,status)
VALUES
 (1,'/synthetic/transcript-1.jsonl','claude',0,1,0,'0',1,'ready'),
 (2,'/synthetic/transcript-2.jsonl','claude',0,2,0,'0',1,'ready'),
 (3,'/synthetic/transcript-3.jsonl','codex',0,3,0,'0',1,'ready'),
 (4,'/synthetic/transcript-4.jsonl','pi',0,4,0,'0',1,'ready');
INSERT INTO transcripts(id,file_id,path,agent,session_id,session_kind,cwd,started_at)
SELECT id,id,path,source,CASE WHEN id<=2 THEN 'shared-thread' ELSE 'thread-'||id END,
 'main','/synthetic','2026-10-01' FROM files;
WITH v(id,transcript_id,line_no,role,kind,model,tool,native,call,ok,ok_source,call_event_id,canonical,ts) AS (VALUES
 (1,1,1,'user','message',NULL,NULL,1,NULL,NULL,NULL,NULL,1,'2026-10-01T00:00:01Z'),
 (2,1,2,'assistant','tool_call','model-a','Bash',NULL,1,1,'flag',NULL,1,'2026-10-01T00:00:02Z'),
 (3,1,3,'user','tool_result',NULL,NULL,NULL,1,1,'flag',2,1,'2026-10-01T00:00:03Z'),
 (4,1,4,'assistant','tool_call','model-a','Read',NULL,2,NULL,'none',NULL,1,'2026-10-01T00:00:04Z'),
 (5,1,5,'user','tool_result',NULL,NULL,NULL,3,0,'flag',NULL,1,'2026-10-01T00:00:05Z'),
 (6,1,6,'assistant','message','model-a',NULL,2,NULL,NULL,NULL,NULL,1,'2026-10-01T00:00:06Z'),
 (7,2,1,'user','message',NULL,NULL,1,NULL,NULL,NULL,NULL,0,'2026-10-01T00:00:01Z'),
 (8,2,2,'user','tool_result',NULL,NULL,NULL,1,1,'flag',2,1,'2026-10-01T00:01:00Z'),
 (9,2,3,'assistant','message','model-a',NULL,2,NULL,NULL,NULL,NULL,0,'2026-10-01T00:00:06Z'),
 (10,2,4,'assistant','message',NULL,NULL,3,NULL,NULL,NULL,NULL,1,NULL),
 (11,3,1,'assistant','tool_call','model-b','exec_command',NULL,4,0,'text',NULL,1,'2026-10-02T00:00:01Z'),
 (12,3,2,'user','tool_result',NULL,NULL,NULL,4,0,'exit_code',11,1,'2026-10-02T00:00:02Z'),
 (13,3,3,'assistant','message','model-b',NULL,NULL,NULL,NULL,NULL,NULL,1,'2026-10-02T00:00:03Z'))
INSERT INTO event_rows(id,transcript_id,line_no,ordinal,ts,role,kind,model,tool,native_id,call_id,ok,ok_source,
 call_event_id,canonical)
SELECT id,transcript_id,line_no,0,ts,role,kind,model,tool,iif(native IS NULL,NULL,unhex(printf('%032d',native))),
 iif(call IS NULL,NULL,unhex(printf('%032d',call))),ok,ok_source,call_event_id,canonical
FROM v;
INSERT INTO event_texts(event_id,text,truncated) VALUES
 (1,'question',0),(3,'output',0),(5,'output without a call',0),(6,'answer',0),(7,'question',0),
 (8,'output in another transcript',0),(9,'answer',0),(10,'',1),(12,'failed',0),(13,'reply',0);
INSERT INTO command_rows(event_id,site,program,argv_json,parsed) VALUES
 (2,0,'git','["git","status"]',1),(11,0,'rg','["rg","needle"]',1),(11,1,NULL,NULL,0);
INSERT INTO denial_rows(event_id,source,class,producer,reason_id) VALUES
 (5,'result','policy',NULL,'synthetic'),(12,'result','user','synthetic','synthetic');
INSERT INTO request_rows(id,transcript_id,line_no,ts,model,canonical,finished,route,route_source,
 uncached_input_tokens,output_tokens)
VALUES
 (1,1,6,'2026-10-01T00:00:06Z','model-a',1,1,NULL,NULL,10,5),
 (2,2,3,'2026-10-01T00:00:06Z','model-a',0,1,NULL,NULL,10,5),
 (3,3,3,'2026-10-02T00:00:03Z','model-b',1,1,'openai','session_meta.model_provider',20,7);
