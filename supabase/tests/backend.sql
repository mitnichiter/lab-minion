-- Run after bootstrap.sql + migration with ON_ERROR_STOP enabled. All fixtures roll back.
begin;
insert into auth.users(id,email) values
 ('00000000-0000-4000-8000-000000000101','minion-admin@example.invalid'),
 ('00000000-0000-4000-8000-000000000102','minion-viewer@example.invalid'),
 ('00000000-0000-4000-8000-000000000103','minion-outsider@example.invalid');
insert into public.labs(lab_id,name) values
 ('00000000-0000-4000-8000-000000000201','Lab A'),('00000000-0000-4000-8000-000000000202','Lab B');
insert into public.lab_memberships(user_id,lab_id,role) values
 ('00000000-0000-4000-8000-000000000101','00000000-0000-4000-8000-000000000201','admin'),
 ('00000000-0000-4000-8000-000000000102','00000000-0000-4000-8000-000000000201','viewer'),
 ('00000000-0000-4000-8000-000000000103','00000000-0000-4000-8000-000000000202','admin');
insert into public.computers(device_id,lab_id,name) values
 ('00000000-0000-4000-8000-000000000301','00000000-0000-4000-8000-000000000201','PC A'),
 ('00000000-0000-4000-8000-000000000302','00000000-0000-4000-8000-000000000202','PC B');
insert into minion_private.device_credentials(device_id,token_hash,lan_secret_base64)
 values('00000000-0000-4000-8000-000000000301',decode(repeat('a',64),'hex'),encode(decode(repeat('b',64),'hex'),'base64'));

do $$
declare
 d uuid:='00000000-0000-4000-8000-000000000301';
 b1 uuid:='00000000-0000-4000-8000-000000000401'; b2 uuid:='00000000-0000-4000-8000-000000000402'; b3 uuid:='00000000-0000-4000-8000-000000000403';
 s jsonb; h jsonb; request jsonb; result jsonb; seen timestamptz; v_lab uuid;
begin
 s:=jsonb_build_object('schema_version',1,'device_id',d,'boot_id',b1,'sequence',100,'observed_at',now()-interval '15 seconds','uptime_secs',3600,'cpu_percent',10,'memory_used_bytes',500,'memory_total_bytes',1000,'disks','[]'::jsonb,'networks','[]'::jsonb,'processes','[]'::jsonb,'capabilities',jsonb_build_object('screen_capture',true,'input_lock',true,'temperatures',false,'website_policy',true));
 h:=jsonb_build_object('schema_version',1,'device_id',d,'boot_id',b1,'bucket_start',now()-interval '2 minutes','bucket_end',now()-interval '1 minute','first_sequence',80,'last_sequence',99,'sample_count',20,'cpu_avg_percent',10,'cpu_peak_percent',20,'memory_avg_bytes',500,'memory_peak_bytes',600,'memory_total_bytes',1000,'min_disk_available_bytes',null);
 request:=jsonb_build_object('schema_version',1,'latest',s,'history',jsonb_build_array(h));
 result:=public.minion_ingest(repeat('a',64),request);
 if result->>'latest_advanced'<>'true' or result->>'history_accepted'<>'1' then raise exception 'First sample/history must be accepted'; end if;
 select last_seen_at into seen from public.computers where device_id=d;
 update minion_private.device_credentials set last_ingest_at=null where device_id=d;
 result:=public.minion_ingest(repeat('a',64),request);
 if result->>'latest_advanced'<>'false' or result->>'history_accepted'<>'1' then raise exception 'Retry must acknowledge duplicate history without advancing latest'; end if;
 if (select count(*) from public.metric_history where device_id=d)<>1 or (select sum(sample_count) from public.metric_hourly where device_id=d)<>20 then raise exception 'Duplicate history must not inflate minute/hourly metrics'; end if;
 if (select last_seen_at from public.computers where device_id=d) is distinct from seen then raise exception 'Duplicate must not fake a checkin'; end if;
 s:=s||jsonb_build_object('boot_id',b2,'sequence',1,'observed_at',now()-interval '10 seconds','uptime_secs',2);
 update minion_private.device_credentials set last_ingest_at=null where device_id=d;
 result:=public.minion_ingest(repeat('a',64),jsonb_build_object('schema_version',1,'latest',s,'history','[]'::jsonb));
 if result->>'latest_advanced'<>'true' then raise exception 'Credible new boot must replace active session'; end if;
 select last_seen_at into seen from public.computers where device_id=d;
 -- A previously active boot must stay retired even if replay claims a newer timestamp/start.
 s:=s||jsonb_build_object('boot_id',b1,'sequence',200,'observed_at',now()-interval '5 seconds','uptime_secs',0);
 h:=h||jsonb_build_object('first_sequence',101,'last_sequence',120);
 update minion_private.device_credentials set last_ingest_at=null where device_id=d;
 result:=public.minion_ingest(repeat('a',64),jsonb_build_object('schema_version',1,'latest',s,'history',jsonb_build_array(h)));
 if result->>'latest_advanced'<>'false' or result->>'history_accepted'<>'1' then raise exception 'Old boot history is valid but cannot replace live state'; end if;
 if (select boot_id from public.latest_metrics where device_id=d)<>b2 or (select last_seen_at from public.computers where device_id=d) is distinct from seen then raise exception 'Retired boot replay faked liveness'; end if;
 -- An unseen but older session must not become active based solely on arrival order.
 s:=s||jsonb_build_object('boot_id',b3,'sequence',1000,'observed_at',now()-interval '4 seconds','uptime_secs',7200);
 update minion_private.device_credentials set last_ingest_at=null where device_id=d;
 result:=public.minion_ingest(repeat('a',64),jsonb_build_object('schema_version',1,'latest',s,'history','[]'::jsonb));
 if result->>'latest_advanced'<>'false' then raise exception 'Older unknown boot must not replace newer boot'; end if;
 -- A higher sequence from the current boot is insufficient when the observation is stale.
 s:=s||jsonb_build_object('boot_id',b2,'sequence',2,'observed_at',now()-interval '5 minutes','uptime_secs',300);
 update minion_private.device_credentials set last_ingest_at=null where device_id=d;
 result:=public.minion_ingest(repeat('a',64),jsonb_build_object('schema_version',1,'latest',s,'history','[]'::jsonb));
 if result->>'latest_advanced'<>'false' or (select last_seen_at from public.computers where device_id=d) is distinct from seen then raise exception 'Stale batch must not fake liveness'; end if;
 update minion_private.device_credentials set last_ingest_at=null where device_id=d;
 begin
 perform public.minion_ingest(repeat('a',64),jsonb_build_object('schema_version',1,'latest',s||jsonb_build_object('device_id','00000000-0000-4000-8000-000000000302'),'history','[]'::jsonb));
 raise exception 'Expected ownership rejection';
 exception when raise_exception then if sqlerrm='Expected ownership rejection' then raise; end if; end;
 begin
 perform public.minion_grant_material('00000000-0000-4000-8000-000000000102',d,array['session:lock'],60,gen_random_uuid());
 raise exception 'Viewer must not obtain write grant'; exception when insufficient_privilege then null; end;
 result:=public.minion_grant_material('00000000-0000-4000-8000-000000000102',d,array['telemetry:read'],60,gen_random_uuid());
 if result->>'lan_secret_base64' is null then raise exception 'Viewer telemetry grant unavailable'; end if;
 -- Enrollment is one-shot: a second device cannot consume the same code.
 perform public.minion_create_enrollment('00000000-0000-4000-8000-000000000101','00000000-0000-4000-8000-000000000201','New PC',repeat('c',64),60);
 result:=public.minion_enroll(repeat('c',64),'00000000-0000-4000-8000-000000000303','New PC',encode(decode(repeat('d',64),'hex'),'base64'),repeat('e',64));
 begin
 perform public.minion_enroll(repeat('c',64),'00000000-0000-4000-8000-000000000304','Replay',encode(decode(repeat('d',64),'hex'),'base64'),repeat('f',64));
 raise exception 'Enrollment code reused'; exception when invalid_authorization_specification then null; end;
 if exists(select 1 from public.computers where device_id='00000000-0000-4000-8000-000000000304') then raise exception 'Reused code created device'; end if;
 if minion_private.canonical_filter('HTTPS://Example.COM/Case')<>'https://example.com/Case' or minion_private.canonical_filter('.Example.COM')<>'.example.com' then raise exception 'Website canonicalization changed path case or exact host'; end if;
 begin perform minion_private.canonical_filter('*.example.com'); raise exception 'Wildcard accepted'; exception when raise_exception then if sqlerrm='Wildcard accepted' then raise; end if; end;
 begin perform minion_private.canonical_filter('https://example.com/a*'); raise exception 'Path glob accepted'; exception when raise_exception then if sqlerrm='Path glob accepted' then raise; end if; end;
 -- A missed checkin means no recent credible observation, never proof of power-off.
 update public.computers set last_seen_at=now()-interval '3 minutes' where device_id=d;
 perform minion_private.maintenance_tick();
 if not exists(select 1 from public.alerts where device_id=d and kind='missed_checkin' and resolved_at is null) then raise exception 'Missing checkin alert not opened'; end if;
end $$;

set local request.jwt.claim.sub='00000000-0000-4000-8000-000000000102';
set local role authenticated;
do $$ begin
 if (select count(*) from public.computers where device_id='00000000-0000-4000-8000-000000000302')<>0 then raise exception 'Cross-lab read leaked'; end if;
 if (select count(*) from public.computers where device_id='00000000-0000-4000-8000-000000000301')<>1 then raise exception 'Member cannot read own lab'; end if;
 if has_schema_privilege(current_user,'minion_private','USAGE') then raise exception 'Private schema exposed'; end if;
 if has_function_privilege(current_user,'public.minion_ingest(text,jsonb)','EXECUTE') or has_function_privilege(current_user,'public.minion_grant_material(uuid,uuid,text[],integer,uuid)','EXECUTE') or has_function_privilege(current_user,'public.minion_enroll(text,uuid,text,text,text)','EXECUTE') then raise exception 'Privileged RPC exposed to authenticated'; end if;
 update public.lab_memberships set role='admin' where user_id=auth.uid();
 if exists(select 1 from public.lab_memberships where user_id=auth.uid() and role='admin') then raise exception 'Viewer escalated own membership'; end if;
 begin
 insert into public.faults(device_id,lab_id,summary) values('00000000-0000-4000-8000-000000000301','00000000-0000-4000-8000-000000000201','forbidden');
 raise exception 'Viewer wrote fault'; exception when insufficient_privilege then null; end;
 begin perform public.minion_queue_command('00000000-0000-4000-8000-000000000301','unlock','null',60); raise exception 'Viewer queued unlock'; exception when insufficient_privilege then null; end;
end $$;
reset role;
set local request.jwt.claim.sub='00000000-0000-4000-8000-000000000101';
set local role authenticated;
do $$ declare v_id uuid; begin
 update public.lab_memberships set role='viewer' where user_id=auth.uid();
 if not exists(select 1 from public.lab_memberships where user_id=auth.uid() and role='admin') then raise exception 'Admin edited own membership'; end if;
 insert into public.faults(device_id,lab_id,summary) values('00000000-0000-4000-8000-000000000301','00000000-0000-4000-8000-000000000201','real fault');
 v_id:=public.minion_queue_command('00000000-0000-4000-8000-000000000301','lock','{"duration_secs":30,"message":"Classroom maintenance"}',60);
 if v_id is null then raise exception 'Admin command not queued'; end if;
 begin perform public.minion_queue_command('00000000-0000-4000-8000-000000000302','unlock','null',60); raise exception 'Cross-lab command queued'; exception when insufficient_privilege then null; end;
 perform public.minion_set_website_policy('00000000-0000-4000-8000-000000000301','{"policy_id":"00000000-0000-4000-8000-000000000501","version":1,"blocked_urls":["example.com"],"allowed_urls":["https://example.com/Allowed"]}');
end $$;
reset role;

do $$ declare result jsonb; v_command uuid; v_event uuid:=gen_random_uuid(); d uuid:='00000000-0000-4000-8000-000000000301'; payload jsonb; begin
 select command_id into v_command from public.device_commands where device_id=d and kind='lock';
 payload:=jsonb_build_object('schema_version',1,'audit',jsonb_build_array(jsonb_build_object('event_id',v_event,'device_id',d,'actor','forged-admin','action','process.started','occurred_at',now(),'command_id',null,'outcome','observed','details',jsonb_build_object('name','notepad.exe'))),'command_results','[]'::jsonb);
 result:=public.minion_device_sync(repeat('a',64),payload);
 if result->>'accepted'<>'true' or result->>'audit_accepted'<>'1' or jsonb_array_length(result->'commands')<>1 or jsonb_array_length(result->'policies')<>1 then raise exception 'Device sync did not deliver real policy/command or acknowledge audit'; end if;
 if (select actor from public.audit_events where event_id=v_event)<>'device:'||d::text then raise exception 'Device audit impersonated user'; end if;
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 payload:=payload||jsonb_build_object('command_results',jsonb_build_array(jsonb_build_object('command_id',v_command,'status','applied','error',null)));
 result:=public.minion_device_sync(repeat('a',64),payload);
 if result->>'audit_accepted'<>'1' or result->>'command_results_accepted'<>'1' or jsonb_array_length(result->'commands')<>0 then raise exception 'Idempotent audit or applied command acknowledgement failed'; end if;
 if (select count(*) from public.audit_events where event_id=v_event)<>1 then raise exception 'Audit retry duplicated'; end if;
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 payload:=jsonb_set(payload,'{audit,0,device_id}','"00000000-0000-4000-8000-000000000302"');
 begin perform public.minion_device_sync(repeat('a',64),payload); raise exception 'Cross-device audit accepted'; exception when raise_exception then if sqlerrm='Cross-device audit accepted' then raise; end if; end;
 update public.device_commands set status='queued',issued_at=now()-interval '2 minutes',expires_at=now()-interval '1 minute' where command_id=v_command;
 result:=public.minion_device_sync(repeat('a',64),'{"schema_version":1,"audit":[],"command_results":[]}');
 if jsonb_array_length(result->'commands')<>0 or (select status from public.device_commands where command_id=v_command)<>'expired' then raise exception 'Expired command replayed'; end if;
end $$;
set local role anon;
do $$ begin
 if has_function_privilege(current_user,'public.minion_ingest(text,jsonb)','EXECUTE') or has_function_privilege(current_user,'public.minion_create_enrollment(uuid,uuid,text,text,integer)','EXECUTE') then raise exception 'Privileged RPC exposed to anon'; end if;
 if has_table_privilege(current_user,'public.latest_metrics','SELECT') then raise exception 'Anonymous telemetry exposed'; end if;
end $$;
reset role;
rollback;
select 'Backend consumer assertions completed; fixtures rolled back' as result;
