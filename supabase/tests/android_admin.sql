-- Run after bootstrap.sql and migrations 1..3 with ON_ERROR_STOP. Fixtures roll back; no device executes commands.
begin;
create function pg_temp.expect_error(statement text,expected_code text) returns void language plpgsql as $$
begin
 execute statement;
 raise exception 'Statement was unexpectedly accepted' using errcode='ZX001';
exception when others then
 if sqlstate<>expected_code then raise exception 'Expected SQLSTATE %, got %: %',expected_code,sqlstate,sqlerrm; end if;
end; $$;
insert into auth.users(id,email) values
 ('00000000-0000-4000-8000-000000001101','android-test-admin@example.invalid'),
 ('00000000-0000-4000-8000-000000001102','android-test-viewer@example.invalid'),
 ('00000000-0000-4000-8000-000000001103','android-test-other@example.invalid');
insert into public.labs(lab_id,name) values
 ('00000000-0000-4000-8000-000000001201','Android Lab A'),('00000000-0000-4000-8000-000000001202','Android Lab B');
insert into public.lab_memberships(user_id,lab_id,role) values
 ('00000000-0000-4000-8000-000000001101','00000000-0000-4000-8000-000000001201','admin'),
 ('00000000-0000-4000-8000-000000001102','00000000-0000-4000-8000-000000001201','viewer'),
 ('00000000-0000-4000-8000-000000001103','00000000-0000-4000-8000-000000001202','admin');
insert into public.computers(device_id,lab_id,name) values
 ('00000000-0000-4000-8000-000000001301','00000000-0000-4000-8000-000000001201','Existing PC without public certificate'),
 ('00000000-0000-4000-8000-000000001302','00000000-0000-4000-8000-000000001202','Other Lab PC');
insert into minion_private.device_credentials(device_id,token_hash,lan_secret_base64) values
 ('00000000-0000-4000-8000-000000001301',decode(repeat('e',64),'hex'),encode(decode(repeat('f',64),'hex'),'base64')),
 ('00000000-0000-4000-8000-000000001302',decode(repeat('9',64),'hex'),encode(decode(repeat('8',64),'hex'),'base64'));

-- Atomic first claim; response-loss retry requires BOTH the persisted instance and its independent proof.
do $$
declare
 actor uuid:='00000000-0000-4000-8000-000000001101'; lab uuid:='00000000-0000-4000-8000-000000001201';
 instance uuid:='00000000-0000-4000-8000-000000001401'; result jsonb; client uuid;
begin
 perform public.minion_create_admin_bootstrap(actor,lab,repeat('a',64),3600);
 result:=public.minion_admin_bootstrap(repeat('a',64),instance,repeat('c',64),repeat('b',64));
 client:=(result->>'client_id')::uuid;
 if result->>'lab_id'<>lab::text or result->>'lab_name'<>'Android Lab A' then raise exception 'Bootstrap did not bind provisioned lab'; end if;
 perform pg_temp.expect_error(format('select public.minion_admin_bootstrap(%L,%L,%L,%L)',repeat('a',64),gen_random_uuid(),repeat('c',64),repeat('d',64)),'28000');
 perform pg_temp.expect_error(format('select public.minion_admin_bootstrap(%L,%L,%L,%L)',repeat('a',64),instance,repeat('0',64),repeat('d',64)),'28000');
 result:=public.minion_admin_bootstrap(repeat('a',64),instance,repeat('c',64),repeat('d',64));
 if result->>'client_id'<>client::text or (select count(*) from minion_private.admin_clients where instance_id=instance)<>1 then raise exception 'Retry created a second identity'; end if;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,%L,%L)',repeat('b',64),'snapshot','{}'),'28000');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,%L,%L)',repeat('e',64),'snapshot','{}'),'28000');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,%L,%L)','22e7806d3a266fb6953fb3b603e4e2adc6d72b24cbb6436cf139d4c0e36fe1ae','snapshot','{}'),'28000');
 perform pg_temp.expect_error('select public.minion_admin_api(null,''snapshot'',''{}'')','28000');
 perform pg_temp.expect_error(format('select public.minion_admin_bootstrap(%L,%L,%L,%L)',repeat('7',64),instance,repeat('c',64),repeat('1',64)),'28000');
 perform pg_temp.expect_error(format('select public.minion_create_admin_bootstrap(%L,%L,%L,3600)','00000000-0000-4000-8000-000000001102',lab,repeat('6',64)),'42501');
 perform pg_temp.expect_error(format('select public.minion_create_admin_bootstrap(%L,%L,%L,3600)',actor,lab,'22e7806d3a266fb6953fb3b603e4e2adc6d72b24cbb6436cf139d4c0e36fe1ae'),'P0001');
 if not exists(select 1 from minion_private.admin_security_events where client_id=client and action='admin.token.rotated' and actor_id=actor) then raise exception 'Bootstrap retry did not audit token rotation'; end if;
end; $$;

-- Cloud JSON is scoped, preserves nullable transport metadata, and never exports device signing material.
do $$
declare
 token text:=repeat('d',64); d uuid:='00000000-0000-4000-8000-000000001301';
 other uuid:='00000000-0000-4000-8000-000000001302'; result jsonb; q jsonb; fault uuid; job uuid; cmd uuid; alert uuid;
 policy jsonb:='{"policy_id":"00000000-0000-4000-8000-000000001501","version":1,"blocked_urls":["HTTPS://Example.COM/Case"],"allowed_urls":[]}';
 h jsonb; b uuid:=gen_random_uuid();
begin
 result:=public.minion_admin_api(token,'snapshot','{}');
 if result->>'lab_name'<>'Android Lab A' or jsonb_array_length(result->'devices')<>1 or result#>>'{devices,0,device_id}'<>d::text or result#>'{devices,0,tls_certificate_pem}'<>'null'::jsonb then raise exception 'Snapshot scope or honest missing certificate changed'; end if;
 if result::text like '%lan_secret%' or result::text like '%token_hash%' or result::text like '%recovery_hash%' then raise exception 'Snapshot leaked private credential metadata'; end if;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''snapshot'',%L)',token,jsonb_build_object('lab_id',other)::text),'P0001');
 foreach q in array array[
   jsonb_build_object('action','history','payload',jsonb_build_object('device_id',other,'range_hours',1)),
   jsonb_build_object('action','grant','payload',jsonb_build_object('device_id',other,'scopes',jsonb_build_array('telemetry:read'),'ttl_secs',60)),
   jsonb_build_object('action','command','payload',jsonb_build_object('device_id',other,'kind','unlock','duration_secs',null,'message',null)),
   jsonb_build_object('action','policy_get','payload',jsonb_build_object('device_id',other)),
   jsonb_build_object('action','policy_set','payload',jsonb_build_object('device_id',other,'policy',policy)),
   jsonb_build_object('action','retire','payload',jsonb_build_object('device_id',other)),
   jsonb_build_object('action','create_fault','payload',jsonb_build_object('device_id',other,'summary','Cross-lab attempt')),
   jsonb_build_object('action','schedule_maintenance','payload',jsonb_build_object('device_id',other,'summary','Cross-lab attempt','due_at',now()))
 ] loop
   perform pg_temp.expect_error(format('select public.minion_admin_api(%L,%L,%L,%L)',token,q->>'action',q->'payload',gen_random_uuid()),'P0002');
 end loop;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''grant'',%L,%L)',token,jsonb_build_object('device_id',d,'scopes',jsonb_build_array('admin'),'ttl_secs',60),gen_random_uuid()),'P0001');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''grant'',%L,%L)',token,jsonb_build_object('device_id',d,'scopes',jsonb_build_array('screen:view'),'ttl_secs',901),gen_random_uuid()),'P0001');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''grant'',%L,%L)',token,jsonb_build_object('device_id',d,'scopes',jsonb_build_array('screen:view','screen:view'),'ttl_secs',60),gen_random_uuid()),'P0001');
 result:=public.minion_admin_api(token,'grant',jsonb_build_object('device_id',d,'scopes',jsonb_build_array('telemetry:read','screen:view'),'ttl_secs',900),gen_random_uuid());
 if result->>'actor_id'<>'00000000-0000-4000-8000-000000001101' or result->>'lan_secret_base64'<>(select lan_secret_base64 from minion_private.device_credentials where device_id=d) then raise exception 'Per-device grant material is not server scoped'; end if;
 result:=public.minion_admin_api(token,'command',jsonb_build_object('device_id',d,'kind','lock','duration_secs',30,'message','Classroom maintenance'));
 cmd:=(result->>'command_id')::uuid;
 if result->>'status'<>'queued' or (result->>'expires_at')::timestamptz>now()+interval '60 seconds' then raise exception 'Command not bounded and queued'; end if;
 if (select actor from public.device_commands where command_id=cmd)<>'00000000-0000-4000-8000-000000001101'::uuid then raise exception 'Command actor was not server derived'; end if;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',token,jsonb_build_object('device_id',d,'kind','lock','duration_secs',301,'message','Too long')),'P0001');
 update public.device_commands set status='applied',completed_at=now() where command_id=cmd;
 result:=public.minion_admin_api(token,'command_status',jsonb_build_object('command_id',cmd));
 if result->>'status'<>'applied' then raise exception 'Command status not sourced from actual queue acknowledgement'; end if;
 result:=public.minion_admin_api(token,'policy_set',jsonb_build_object('device_id',d,'policy',policy));
 if result->>'saved'<>'true' or result#>>'{policy,blocked_urls,0}'<>'https://example.com/Case' then raise exception 'Saved policy is not canonical or claimed applied'; end if;
 result:=public.minion_admin_api(token,'policy_get',jsonb_build_object('device_id',d));
 if result#>>'{policy,version}'<>'1' then raise exception 'Saved policy not returned'; end if;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''policy_set'',%L)',token,jsonb_build_object('device_id',d,'policy',policy)),'P0001');
 insert into public.alerts(device_id,lab_id,kind) select device_id,lab_id,'missed_checkin' from public.computers where device_id=d returning alert_id into alert;
 perform public.minion_admin_api(token,'acknowledge_alert',jsonb_build_object('alert_id',alert));
 if (select acknowledged_at from public.alerts where alert_id=alert) is null then raise exception 'Alert not acknowledged'; end if;
 result:=public.minion_admin_api(token,'create_fault',jsonb_build_object('device_id',d,'summary','Fan rattles under load'));
 fault:=(result->>'fault_id')::uuid;
 perform public.minion_admin_api(token,'resolve_fault',jsonb_build_object('fault_id',fault,'notes','Replaced the noisy fan'));
 perform public.minion_admin_api(token,'resolve_fault',jsonb_build_object('fault_id',fault,'notes','Retry after response loss'));
 if (select status from public.faults where fault_id=fault)<>'resolved' or (select count(*) from public.repairs where fault_id=fault)<>1 then raise exception 'Fault resolution was not atomic and retry safe'; end if;
 if (select performed_by from public.repairs where fault_id=fault)<>'00000000-0000-4000-8000-000000001101'::uuid then raise exception 'Repair actor was not server derived'; end if;
 result:=public.minion_admin_api(token,'schedule_maintenance',jsonb_build_object('device_id',d,'summary','Inspect ventilation','due_at',to_char(now()+interval '1 day','YYYY-MM-DD"T"HH24:MI:SS"Z"')));
 job:=(result->>'maintenance_id')::uuid;
 perform public.minion_admin_api(token,'complete_maintenance',jsonb_build_object('maintenance_id',job));
 if (select completed_at from public.maintenance where maintenance_id=job) is null then raise exception 'Maintenance completion not persisted'; end if;
 -- Aggregate real historical bucket units, preserving unsupported CPU as null.
 h:=jsonb_build_object('sample_count',2,'cpu_avg_percent',null,'cpu_peak_percent',null,'memory_avg_bytes',400,'memory_total_bytes',1000);
 insert into public.metric_history(device_id,lab_id,boot_id,first_sequence,last_sequence,bucket_start,bucket_end,sample)
 select d,lab_id,b,1,2,date_trunc('minute',now())-interval '2 minutes',date_trunc('minute',now())-interval '1 minute',h from public.computers where device_id=d;
 result:=public.minion_admin_api(token,'history',jsonb_build_object('device_id',d,'range_hours',1));
 if result#>'{points,0,cpu_percent}'<>'null'::jsonb or result#>>'{points,0,memory_used_bytes}'<>'400' or result#>>'{points,0,memory_total_bytes}'<>'1000' then raise exception 'History units or unsupported CPU altered'; end if;
 -- Every ID-based workflow rejects the other lab, including globally valid UUIDs.
 insert into public.faults(device_id,lab_id,summary,created_by) select other,lab_id,'Foreign fault','00000000-0000-4000-8000-000000001103' from public.computers where device_id=other returning fault_id into fault;
 insert into public.maintenance(device_id,lab_id,summary,due_at,created_by) select other,lab_id,'Foreign maintenance',now(),'00000000-0000-4000-8000-000000001103' from public.computers where device_id=other returning maintenance_id into job;
 insert into public.alerts(device_id,lab_id,kind) select other,lab_id,'missed_checkin' from public.computers where device_id=other returning alert_id into alert;
 insert into public.device_commands(device_id,lab_id,kind,payload,expires_at,actor) select other,lab_id,'unlock','null',now()+interval '60 seconds','00000000-0000-4000-8000-000000001103' from public.computers where device_id=other returning command_id into cmd;
 foreach q in array array[
   jsonb_build_object('action','resolve_fault','payload',jsonb_build_object('fault_id',fault,'notes','Foreign attempt')),
   jsonb_build_object('action','complete_maintenance','payload',jsonb_build_object('maintenance_id',job)),
   jsonb_build_object('action','acknowledge_alert','payload',jsonb_build_object('alert_id',alert)),
   jsonb_build_object('action','command_status','payload',jsonb_build_object('command_id',cmd))
 ] loop
   perform pg_temp.expect_error(format('select public.minion_admin_api(%L,%L,%L)',token,q->>'action',q->'payload'),'P0002');
 end loop;
 -- Retiring expires pending commands and rejects future grants/cloud input, without deleting telemetry.
 result:=public.minion_admin_api(token,'command',jsonb_build_object('device_id',d,'kind','unlock','duration_secs',null,'message',null));
 cmd:=(result->>'command_id')::uuid;
 perform public.minion_admin_api(token,'retire',jsonb_build_object('device_id',d));
 if (select retired_at from public.computers where device_id=d) is null or (select status from public.device_commands where command_id=cmd)<>'expired' or not exists(select 1 from public.metric_history where device_id=d) then raise exception 'Retirement failed revocation/expiration/history preservation'; end if;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''grant'',%L,%L)',token,jsonb_build_object('device_id',d,'scopes',jsonb_build_array('telemetry:read'),'ttl_secs',60),gen_random_uuid()),'42501');
 perform pg_temp.expect_error(format('select public.minion_device_sync(%L,%L)',repeat('e',64),'{"schema_version":1,"audit":[],"command_results":[]}'),'28000');
 if not exists(select 1 from public.audit_events where device_id=d and action='fault.resolved' and actor='00000000-0000-4000-8000-000000001101') then raise exception 'Admin mutation missing server actor audit'; end if;
end; $$;

-- Role downgrade and revocation take effect on every RPC, including bootstrap retries.
do $$
declare client uuid; instance uuid:='00000000-0000-4000-8000-000000001401';
begin
 select client_id into client from minion_private.admin_clients where instance_id=instance;
 update public.lab_memberships set role='viewer' where user_id='00000000-0000-4000-8000-000000001101';
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''snapshot'',''{}'')',repeat('d',64)),'42501');
 perform pg_temp.expect_error(format('select public.minion_admin_bootstrap(%L,%L,%L,%L)',repeat('a',64),instance,repeat('c',64),repeat('1',64)),'42501');
 update public.lab_memberships set role='admin' where user_id='00000000-0000-4000-8000-000000001101';
 update minion_private.admin_rate set request_count=180,bucket_start=date_trunc('minute',clock_timestamp()) where client_id=client;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''snapshot'',''{}'')',repeat('d',64)),'54000');
 perform public.minion_revoke_admin_client(client);
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''snapshot'',''{}'')',repeat('d',64)),'28000');
 perform pg_temp.expect_error(format('select public.minion_admin_bootstrap(%L,%L,%L,%L)',repeat('a',64),instance,repeat('c',64),repeat('1',64)),'28000');
end; $$;

set local role authenticated;
do $$
begin
 if has_function_privilege(current_user,'public.minion_admin_api(text,text,jsonb,uuid)','EXECUTE') or has_function_privilege(current_user,'public.minion_admin_bootstrap(text,uuid,text,text)','EXECUTE') or has_function_privilege(current_user,'public.minion_create_admin_bootstrap(uuid,uuid,text,integer)','EXECUTE') or has_function_privilege(current_user,'public.minion_revoke_admin_client(uuid)','EXECUTE') then raise exception 'Service-only admin RPC exposed to authenticated'; end if;
 if has_schema_privilege(current_user,'minion_private','USAGE') then raise exception 'Private admin credentials exposed'; end if;
 begin perform public.minion_admin_api(repeat('d',64),'snapshot','{}'); raise exception 'Direct authenticated RPC call accepted'; exception when insufficient_privilege then null; end;
end; $$;
reset role;
set local role anon;
do $$
begin
 if has_function_privilege(current_user,'public.minion_admin_api(text,text,jsonb,uuid)','EXECUTE') or has_function_privilege(current_user,'public.minion_admin_bootstrap(text,uuid,text,text)','EXECUTE') or has_function_privilege(current_user,'public.minion_register_device(text,uuid,text,text,text,text)','EXECUTE') then raise exception 'Service-only RPC exposed to anon'; end if;
 if has_table_privilege(current_user,'public.computers','SELECT') then raise exception 'Anonymous certificate/device metadata exposed'; end if;
end; $$;
reset role;
rollback;
select 'Android admin consumer/security assertions completed; fixtures rolled back' as result;
