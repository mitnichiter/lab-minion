-- Apply migrations and bootstrap.sql before running with ON_ERROR_STOP; all fixtures roll back.
begin;
create function pg_temp.expect_error(statement text,expected_code text) returns void language plpgsql as $$
begin
 execute statement;
 raise exception 'Statement was unexpectedly accepted' using errcode='ZX001';
exception when others then
 if sqlstate<>expected_code then raise exception 'Expected SQLSTATE %, got %: %',expected_code,sqlstate,sqlerrm; end if;
end; $$;
insert into auth.users(id,email) values
 ('00000000-0000-4000-8000-000000002101','dual-a@example.invalid'),
 ('00000000-0000-4000-8000-000000002102','dual-b@example.invalid'),
 ('00000000-0000-4000-8000-000000002103','dual-foreign@example.invalid');
insert into public.labs(lab_id,name) values
 ('00000000-0000-4000-8000-000000002201','Dual A'),('00000000-0000-4000-8000-000000002202','Dual B');
insert into public.lab_memberships(user_id,lab_id,role) values
 ('00000000-0000-4000-8000-000000002101','00000000-0000-4000-8000-000000002201','admin'),
 ('00000000-0000-4000-8000-000000002102','00000000-0000-4000-8000-000000002201','admin'),
 ('00000000-0000-4000-8000-000000002103','00000000-0000-4000-8000-000000002202','admin');
insert into public.computers(device_id,lab_id,name) values
 ('00000000-0000-4000-8000-000000002301','00000000-0000-4000-8000-000000002201','Dual PC'),
 ('00000000-0000-4000-8000-000000002302','00000000-0000-4000-8000-000000002201','Other PC'),
 ('00000000-0000-4000-8000-000000002303','00000000-0000-4000-8000-000000002202','Foreign PC');
insert into minion_private.device_credentials(device_id,token_hash,lan_secret_base64)
 select device_id,decode(repeat(case right(device_id::text,1) when '1' then 'a' when '2' then 'b' else 'c' end,64),'hex'),encode(decode(repeat('f',64),'hex'),'base64')
 from public.computers where device_id in('00000000-0000-4000-8000-000000002301','00000000-0000-4000-8000-000000002302','00000000-0000-4000-8000-000000002303');
insert into minion_private.admin_clients(lab_id,actor_id,instance_id,token_hash,recovery_hash) values
 ('00000000-0000-4000-8000-000000002201','00000000-0000-4000-8000-000000002101','00000000-0000-4000-8000-000000002401',decode(repeat('1',64),'hex'),decode(repeat('4',64),'hex')),
 ('00000000-0000-4000-8000-000000002201','00000000-0000-4000-8000-000000002102','00000000-0000-4000-8000-000000002402',decode(repeat('2',64),'hex'),decode(repeat('5',64),'hex')),
 ('00000000-0000-4000-8000-000000002202','00000000-0000-4000-8000-000000002103','00000000-0000-4000-8000-000000002403',decode(repeat('3',64),'hex'),decode(repeat('6',64),'hex'));

do $$
declare
 d uuid:='00000000-0000-4000-8000-000000002301'; other uuid:='00000000-0000-4000-8000-000000002302'; foreign_d uuid:='00000000-0000-4000-8000-000000002303';
 id uuid:=gen_random_uuid(); foreign_id uuid:=gen_random_uuid(); expired_id uuid:=gen_random_uuid(); failed_id uuid:=gen_random_uuid();
 late_id uuid:=gen_random_uuid(); unseen_id uuid:=gen_random_uuid(); stale_id uuid:=gen_random_uuid();
 p jsonb; q jsonb; r jsonb; again jsonb; expiry timestamptz; old_id uuid; message text;
begin
 p:=jsonb_build_object('command_id',id,'device_id',d,'kind','lock','duration_secs',30,'message','Pause €');
 r:=public.minion_admin_api(repeat('1',64),'command',p);
 expiry:=(r->>'expires_at')::timestamptz;
 if r->>'command_id'<>id::text or r->>'status'<>'queued' then raise exception 'Client UUID was not preserved as queued'; end if;
 if (select actor from public.device_commands where command_id=id)<>'00000000-0000-4000-8000-000000002101'::uuid then raise exception 'Actor was not server derived'; end if;
 if (select payload from public.device_commands where command_id=id)<>jsonb_build_object('duration_secs',30,'message','Pause €') then raise exception 'Cloud payload diverges from LAN payload'; end if;
 again:=public.minion_admin_api(repeat('1',64),'command',p);
 if again is distinct from r or (select count(*) from public.audit_events where command_id=id and action='command.queued')<>1 then raise exception 'Exact retry duplicated or changed queued receipt'; end if;
 update public.device_commands set status='applied',completed_at=now() where command_id=id;
 again:=public.minion_admin_api(repeat('1',64),'command',p);
 if again->>'status'<>'applied' or (again->>'expires_at')::timestamptz<>expiry then raise exception 'Applied retry requeued or extended original command'; end if;
 foreach q in array array[
   p||jsonb_build_object('duration_secs',31),p||jsonb_build_object('message','Different'),p||jsonb_build_object('device_id',other),
   jsonb_build_object('command_id',id,'device_id',d,'kind','unlock','duration_secs',null,'message',null)
 ] loop
   perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),q),'LM409');
 end loop;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('2',64),p),'LM409');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p||jsonb_build_object('actor_id','00000000-0000-4000-8000-000000002102')),'P0001');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p||jsonb_build_object('command_id',null)),'P0001');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p||jsonb_build_object('command_id','00000000-0000-0000-0000-000000000000')),'P0001');
 -- Phone, edge and PC count Unicode scalars, reject controls/blank text, and never trim identity.
 foreach message in array array[repeat(chr(128512),256),repeat('a',488)||repeat(chr(128512),12),'  Maintenance €  '] loop
   q:=p||jsonb_build_object('command_id',gen_random_uuid(),'message',message);
   r:=public.minion_admin_api(repeat('1',64),'command',q);
   if (select payload->>'message' from public.device_commands where command_id=(r->>'command_id')::uuid) is distinct from message then raise exception 'Unicode lock payload was normalized or lost'; end if;
 end loop;
 foreach message in array array['',U&' \00A0\2007\202F','Pause'||chr(133),repeat('a',501),repeat(chr(128512),257)] loop
   perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p||jsonb_build_object('command_id',gen_random_uuid(),'message',message)),'P0001');
 end loop;
 -- A known foreign command never exposes its receipt, actor, device, payload, or expiry.
 perform public.minion_admin_api(repeat('3',64),'command',jsonb_build_object('command_id',foreign_id,'device_id',foreign_d,'kind','unlock','duration_secs',null,'message',null));
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command_status'',%L)',repeat('1',64),jsonb_build_object('command_id',foreign_id)),'P0002');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command_status'',%L)',repeat('1',64),jsonb_build_object('command_id',gen_random_uuid())),'P0002');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p||jsonb_build_object('command_id',foreign_id)),'LM409');
 -- Old admin clients omit the identity and receive a fresh server-generated command.
 r:=public.minion_admin_api(repeat('1',64),'command',jsonb_build_object('device_id',d,'kind','unlock','duration_secs',null,'message',null));
 old_id:=(r->>'command_id')::uuid;
 if old_id is null or old_id=id or r->>'status'<>'queued' then raise exception 'Old cloud client compatibility failed'; end if;
 -- Preserve failed helper-not-ready receipts on retry, rather than re-executing later.
 p:=jsonb_build_object('command_id',failed_id,'device_id',d,'kind','unlock','duration_secs',null,'message',null);
 perform public.minion_admin_api(repeat('1',64),'command',p);
 update public.device_commands set status='failed',error='No interactive session',completed_at=now() where command_id=failed_id;
 r:=public.minion_admin_api(repeat('1',64),'command',p);
 if r->>'status'<>'failed' or r->>'error'<>'No interactive session' then raise exception 'Failed original receipt lost'; end if;
 -- An expired queue retry stays expired and never refreshes issuance, even before PC sync.
 p:=jsonb_build_object('command_id',expired_id,'device_id',d,'kind','lock','duration_secs',20,'message','Earlier LAN pause');
 perform public.minion_admin_api(repeat('1',64),'command',p);
 update public.device_commands set issued_at=now()-interval '2 minutes',expires_at=now()-interval '1 minute' where command_id=expired_id;
 r:=public.minion_admin_api(repeat('1',64),'command',p);
 if r->>'status'<>'expired' or (r->>'expires_at')::timestamptz<>now()-interval '1 minute' then raise exception 'Expired retry resurrected command'; end if;
 -- LAN may already have applied it: only the authenticated PC can acknowledge that actual result.
 r:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',1,'audit','[]'::jsonb,'command_results',jsonb_build_array(jsonb_build_object('command_id',expired_id,'status','applied','error',null))));
 r:=public.minion_admin_api(repeat('1',64),'command_status',jsonb_build_object('command_id',expired_id));
 if r->>'status'<>'applied' then raise exception 'Actual LAN application was hidden by cloud queue expiry'; end if;
 -- Repeated/later acknowledgements cannot overwrite the original actual terminal result.
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 perform public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',1,'audit','[]'::jsonb,'command_results',jsonb_build_array(jsonb_build_object('command_id',expired_id,'status','failed','error','Late contradictory retry'),jsonb_build_object('command_id',foreign_id,'status','applied','error',null))));
 if (select status from public.device_commands where command_id=expired_id)<>'applied' or (select status from public.device_commands where command_id=foreign_id)<>'queued' or (select device_confirmed_at from public.device_commands where command_id=foreign_id) is not null then raise exception 'Replay or cross-device acknowledgement changed another receipt'; end if;
 -- A PC returning after the 60-second queue TTL must still discover the LAN-applied UUID.
 perform public.minion_admin_api(repeat('1',64),'command',jsonb_build_object('command_id',late_id,'device_id',d,'kind','lock','duration_secs',30,'message','LAN already applied'));
 perform public.minion_admin_api(repeat('1',64),'command',jsonb_build_object('command_id',unseen_id,'device_id',d,'kind','unlock','duration_secs',null,'message',null));
 update public.device_commands set issued_at=now()-interval '2 minutes',expires_at=now()-interval '1 minute' where command_id in(late_id,unseen_id);
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 r:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',1,'audit','[]'::jsonb,'command_results','[]'::jsonb));
 if jsonb_array_length(r->'commands')=0 or exists(select 1 from jsonb_array_elements(r->'commands') x where (x->'envelope'->>'expires_at')::timestamptz<=now()) then raise exception 'Legacy sync did not preserve live-only delivery'; end if;
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 r:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',2,'audit','[]'::jsonb,'command_results','[]'::jsonb));
 if (select count(*) from jsonb_array_elements(r->'commands') x where (x->'envelope'->>'command_id')::uuid in(late_id,unseen_id) and (x->'envelope'->>'expires_at')::timestamptz<now())<>2 then raise exception 'Expired unseen identities were not reconciled'; end if;
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 perform public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',1,'audit','[]'::jsonb,'command_results',jsonb_build_array(jsonb_build_object('command_id',late_id,'status','applied','error',null),jsonb_build_object('command_id',unseen_id,'status','expired','error',null))));
 if (select status from public.device_commands where command_id=late_id)<>'applied' or (select status from public.device_commands where command_id=unseen_id)<>'expired' or exists(select 1 from public.device_commands where command_id in(late_id,unseen_id) and device_confirmed_at is null) then raise exception 'Delayed LAN result or unchanged expiry confirmation was lost'; end if;
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 r:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',2,'audit','[]'::jsonb,'command_results','[]'::jsonb));
 if exists(select 1 from jsonb_array_elements(r->'commands') x where (x->'envelope'->>'command_id')::uuid in(late_id,unseen_id)) then raise exception 'Confirmed terminal identities were redelivered'; end if;
 -- Full queues still allow exact retries, but cannot admit another identity.
 insert into public.device_commands(device_id,lab_id,kind,payload,expires_at,actor)
 select d,'00000000-0000-4000-8000-000000002201','unlock','null',now()+interval '60 seconds','00000000-0000-4000-8000-000000002101'
 from generate_series(1,100-(select count(*)::integer from public.device_commands where device_id=d and status='queued' and expires_at>now()));
 perform public.minion_admin_api(repeat('1',64),'command',p);
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p||jsonb_build_object('command_id',gen_random_uuid())),'54000');
 -- Both queues remain bounded and make progress even with 100 live commands.
 insert into public.device_commands(command_id,device_id,lab_id,kind,payload,issued_at,expires_at,actor,status)
 values(stale_id,d,'00000000-0000-4000-8000-000000002201','unlock','null',now()-interval '8 days',now()-interval '8 days'+interval '60 seconds','00000000-0000-4000-8000-000000002101','expired');
 insert into public.device_commands(device_id,lab_id,kind,payload,issued_at,expires_at,actor,status)
 select d,'00000000-0000-4000-8000-000000002201','unlock','null',now()-interval '2 minutes',now()-interval '1 minute','00000000-0000-4000-8000-000000002101','expired' from generate_series(1,20);
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 r:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',1,'audit','[]'::jsonb,'command_results','[]'::jsonb));
 if jsonb_array_length(r->'commands')<>100 or exists(select 1 from jsonb_array_elements(r->'commands') x where (x->'envelope'->>'expires_at')::timestamptz<=now()) then raise exception 'Legacy sync returned expired commands or lost its live capacity'; end if;
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 r:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',2,'audit','[]'::jsonb,'command_results','[]'::jsonb));
 if jsonb_array_length(r->'commands')<>100 or (select count(*) from jsonb_array_elements(r->'commands') x where (x->'envelope'->>'expires_at')::timestamptz<now())<>10 or exists(select 1 from jsonb_array_elements(r->'commands') x where x->'envelope'->>'command_id'=stale_id::text) then raise exception 'Expired reconciliation starved live delivery or exceeded its window/budget'; end if;
 select jsonb_agg(jsonb_build_object('command_id',x->'envelope'->>'command_id','status','expired','error',null)) into q from jsonb_array_elements(r->'commands') x where (x->'envelope'->>'expires_at')::timestamptz<now();
 update minion_private.device_credentials set last_sync_at=null where device_id=d;
 again:=public.minion_device_sync(repeat('a',64),jsonb_build_object('schema_version',2,'audit','[]'::jsonb,'command_results',q));
 if (select count(*) from jsonb_array_elements(again->'commands') x where (x->'envelope'->>'expires_at')::timestamptz<now())<>10 or exists(select 1 from jsonb_array_elements(again->'commands') x join jsonb_array_elements(q) y on x->'envelope'->>'command_id'=y->>'command_id') then raise exception 'Unchanged expired confirmations did not advance reconciliation'; end if;
 -- Current authority is rechecked before even an exact retry.
 update public.lab_memberships set role='viewer' where user_id='00000000-0000-4000-8000-000000002101';
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p),'42501');
 update public.lab_memberships set role='admin' where user_id='00000000-0000-4000-8000-000000002101';
 update minion_private.device_credentials set status='revoked' where device_id=d;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p),'42501');
 update minion_private.device_credentials set status='active' where device_id=d;
 update public.computers set retired_at=now() where device_id=d;
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p),'42501');
 update minion_private.admin_clients set revoked_at=now() where token_hash=decode(repeat('1',64),'hex');
 perform pg_temp.expect_error(format('select public.minion_admin_api(%L,''command'',%L)',repeat('1',64),p),'28000');
end; $$;
do $$
declare id uuid:=gen_random_uuid(); r jsonb;
begin
 insert into public.device_commands(command_id,device_id,lab_id,kind,payload,issued_at,expires_at,actor,status,error,completed_at)
 values(id,'00000000-0000-4000-8000-000000002302','00000000-0000-4000-8000-000000002201','unlock','null',now()-interval '31 days',now()-interval '31 days'+interval '60 seconds','00000000-0000-4000-8000-000000002102','failed','Original result',now()-interval '31 days');
 perform minion_private.maintenance_tick();
 r:=public.minion_admin_api(repeat('2',64),'command',jsonb_build_object('command_id',id,'device_id','00000000-0000-4000-8000-000000002302','kind','unlock','duration_secs',null,'message',null));
 if r->>'status'<>'failed' or r->>'error'<>'Original result' or (r->>'expires_at')::timestamptz<>now()-interval '31 days'+interval '60 seconds' then raise exception 'Retention cleanup resurrected an old command identity'; end if;
end; $$;
set local role anon;
do $$ begin
 if has_function_privilege(current_user,'public.minion_queue_command(uuid,text,jsonb,integer,uuid)','EXECUTE') then raise exception 'Anonymous queue exposed'; end if;
end; $$;
reset role;
rollback;
select 'Dual control identity, replay, queue acknowledgement and authority assertions completed; fixtures rolled back' as result;
