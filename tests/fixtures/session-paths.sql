INSERT INTO files(id,path,key,source,dev,inode,size,stamp,parser,status)
VALUES
 (1,'/synthetic/transcript-1.jsonl','transcript-1.jsonl','codex',0,1,0,'',1,'ready'),
 (2,'/synthetic/transcript-2.jsonl','transcript-2.jsonl','codex',0,2,0,'',1,'ready'),
 (3,'/synthetic/transcript-3.jsonl','transcript-3.jsonl','codex',0,3,0,'',1,'ready');
INSERT INTO transcripts(id,file_id,path,agent,session_id,session_kind,cwd,started_at)
SELECT id,id,path,source,CASE WHEN id<=2 THEN 'shared-thread' ELSE 'other-thread' END,
 'main','/synthetic','2026-10-01' FROM files;
INSERT INTO records(transcript_id,line_no,byte_off,byte_len,digest)
VALUES
 (1,1,0,0,zeroblob(8)),(1,2,0,0,zeroblob(8)),
 (2,1,0,0,zeroblob(8)),(2,2,0,0,zeroblob(8)),(2,3,0,0,zeroblob(8)),
 (3,1,0,0,zeroblob(8));
INSERT INTO event_rows(transcript_id,line_no,ordinal,ts,role,kind,ok_source,canonical)
SELECT transcript_id,line_no,0,'2026-10-01','assistant','tool_call','none',1 FROM records;
