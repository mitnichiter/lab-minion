begin;

alter table public.device_commands add column device_confirmed_at timestamptz;
create index device_commands_unconfirmed_expired on public.device_commands(device_id,expires_at,command_id)
 where status='expired' and device_confirmed_at is null;

-- The optional identity preserves old four-argument callers while both transports share one UUID.
drop function public.minion_queue_command(uuid,text,jsonb,integer);
create function public.minion_queue_command(p_device uuid,p_kind text,p_payload jsonb,p_ttl integer default 60,p_command_id uuid default null)
returns uuid language plpgsql security definer set search_path='' set statement_timeout='8s' as $$
declare v_lab uuid; v_id uuid:=coalesce(p_command_id,gen_random_uuid()); old public.device_commands;
begin
 select lab_id into v_lab from public.computers where device_id=p_device and retired_at is null for update;
 if not found or not public.minion_has_role(v_lab,array['admin','technician']) or not exists(select 1 from minion_private.device_credentials where device_id=p_device and status='active') then raise exception 'Forbidden' using errcode='42501'; end if;
 if p_ttl is null or p_ttl not between 1 and 300 or p_kind is null or p_kind not in('lock','unlock') or v_id='00000000-0000-0000-0000-000000000000'::uuid then raise exception 'Invalid command'; end if;
 if p_kind='lock' then
   if p_payload is null or not minion_private.admin_keys(p_payload,array['duration_secs','message']) or not minion_private.uint(p_payload->'duration_secs') or (p_payload->>'duration_secs')::numeric not between 1 and 300 or jsonb_typeof(p_payload->'message') is distinct from 'string' or length(p_payload->>'message') not between 1 and 500 or octet_length(p_payload->>'message')>1024 or p_payload->>'message'~'[[:cntrl:]]' or p_payload->>'message'~U&'[\0080-\009F]' or p_payload->>'message'!~U&'[^ \00A0\1680\2000-\200A\2028\2029\202F\205F\3000]' then raise exception 'Invalid lock'; end if;
 elsif p_payload is distinct from 'null'::jsonb then raise exception 'Unlock payload must be null'; end if;
 -- Device serialization bounds the queue; the primary key arbitrates same-ID races across devices.
 select * into old from public.device_commands where command_id=v_id and lab_id=v_lab for update;
 if found then
   if old.device_id<>p_device or old.actor<>auth.uid() or old.kind<>p_kind or old.payload is distinct from p_payload then raise exception 'Command identity conflict' using errcode='LM409'; end if;
   update public.device_commands set status='expired',completed_at=now() where command_id=v_id and status='queued' and expires_at<=now();
   return v_id;
 end if;
 if (select count(*) from public.device_commands where device_id=p_device and status='queued' and expires_at>now())>=100 then raise exception 'Command queue full' using errcode='54000'; end if;
 insert into public.device_commands(command_id,device_id,lab_id,kind,payload,expires_at,actor)
 values(v_id,p_device,v_lab,p_kind,p_payload,now()+make_interval(secs=>p_ttl),auth.uid()) on conflict(command_id) do nothing;
 if not found then raise exception 'Command identity conflict' using errcode='LM409'; end if;
 insert into public.audit_events values(gen_random_uuid(),p_device,v_lab,auth.uid()::text,'command.queued',now(),now(),v_id,'queued',jsonb_build_object('kind',p_kind));
 return v_id;
end; $$;
revoke all on function public.minion_queue_command(uuid,text,jsonb,integer,uuid) from public,anon;
grant execute on function public.minion_queue_command(uuid,text,jsonb,integer,uuid) to authenticated;

create or replace function public.minion_admin_api(p_token_hash text,p_action text,p_payload jsonb,p_jti uuid default null)
returns jsonb language plpgsql security definer set search_path='' set statement_timeout='8s' as $$
declare
 c minion_private.admin_clients; v_device uuid; v_id uuid; v_lab uuid; v_retired timestamptz;
 v_keys text[]; v_result jsonb; v_policy jsonb; v_scopes text[]; v_ttl integer; v_count integer; v_mutations integer;
 v_bucket timestamptz:=date_trunc('minute',clock_timestamp()); v_mutation boolean;
begin
 if p_token_hash is null or p_token_hash !~ '^[0-9a-f]{64}$' then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into c from minion_private.admin_clients where token_hash=decode(p_token_hash,'hex') and revoked_at is null for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 if not exists(select 1 from public.lab_memberships where user_id=c.actor_id and lab_id=c.lab_id and role='admin') then raise exception 'Forbidden' using errcode='42501'; end if;
 if p_payload is null or octet_length(p_payload::text)>65536 or jsonb_typeof(p_payload)<>'object' then raise exception 'Invalid payload'; end if;
 case p_action
 when 'snapshot' then v_keys:=array[]::text[];
 when 'history' then v_keys:=array['device_id','range_hours'];
 when 'grant' then v_keys:=array['device_id','scopes','ttl_secs'];
 when 'command' then v_keys:=array['device_id','kind','duration_secs','message']; if p_payload ? 'command_id' then v_keys:=v_keys||array['command_id']; end if;
 when 'command_status' then v_keys:=array['command_id'];
 when 'policy_get','retire' then v_keys:=array['device_id'];
 when 'policy_set' then v_keys:=array['device_id','policy'];
 when 'acknowledge_alert' then v_keys:=array['alert_id'];
 when 'create_fault' then v_keys:=array['device_id','summary'];
 when 'resolve_fault' then v_keys:=array['fault_id','notes'];
 when 'schedule_maintenance' then v_keys:=array['device_id','summary','due_at'];
 when 'complete_maintenance' then v_keys:=array['maintenance_id'];
 else raise exception 'Invalid action';
 end case;
 if not minion_private.admin_keys(p_payload,v_keys) then raise exception 'Invalid action payload'; end if;
 v_mutation:=p_action not in('snapshot','history','command_status','policy_get');
 insert into minion_private.admin_rate as r(client_id,bucket_start,request_count,mutation_count) values(c.client_id,v_bucket,1,case when v_mutation then 1 else 0 end)
 on conflict(client_id) do update set bucket_start=v_bucket,request_count=case when r.bucket_start=v_bucket then r.request_count+1 else 1 end,mutation_count=case when r.bucket_start=v_bucket then r.mutation_count else 0 end+case when v_mutation then 1 else 0 end
 returning request_count,mutation_count into v_count,v_mutations;
 if v_count>180 or v_mutations>60 then raise exception 'Rate limit' using errcode='54000'; end if;
 update minion_private.admin_clients set last_seen_at=now() where client_id=c.client_id;
 perform set_config('request.jwt.claim.sub',c.actor_id::text,true);
 perform set_config('request.jwt.claims',jsonb_build_object('sub',c.actor_id,'role','authenticated')::text,true);

 if p_action='snapshot' then
   return jsonb_build_object('lab_id',c.lab_id,'lab_name',(select name from public.labs where lab_id=c.lab_id),'server_received_at',clock_timestamp(),
   'devices',(select coalesce(jsonb_agg(jsonb_build_object('device_id',d.device_id,'name',d.name,'enrolled_at',d.enrolled_at,'last_seen_at',d.last_seen_at,'retired_at',d.retired_at,'latest',m.sample,'received_at',m.received_at,'tls_certificate_pem',d.tls_certificate_pem) order by d.retired_at nulls first,d.enrolled_at desc),'[]') from (select * from public.computers where lab_id=c.lab_id order by retired_at nulls first,enrolled_at desc limit 256) d left join public.latest_metrics m on m.device_id=d.device_id),
   'alerts',(select coalesce(jsonb_agg(to_jsonb(a)-'lab_id'),'[]') from (select * from public.alerts where lab_id=c.lab_id order by resolved_at nulls first,opened_at desc limit 256) a),
   'faults',(select coalesce(jsonb_agg(to_jsonb(f)-'lab_id'-'created_by'),'[]') from (select * from public.faults where lab_id=c.lab_id order by created_at desc limit 256) f),
   'repairs',(select coalesce(jsonb_agg(to_jsonb(r)-'lab_id'-'performed_by'),'[]') from (select * from public.repairs where lab_id=c.lab_id order by performed_at desc limit 256) r),
   'maintenance',(select coalesce(jsonb_agg(to_jsonb(m)-'lab_id'-'created_by'),'[]') from (select * from public.maintenance where lab_id=c.lab_id order by completed_at nulls first,due_at limit 256) m),
   'audit',(select coalesce(jsonb_agg(to_jsonb(a)-'lab_id'-'received_at'-'command_id'),'[]') from (select * from public.audit_events where lab_id=c.lab_id order by occurred_at desc limit 100) a));
 end if;

 if p_payload ? 'device_id' then
   v_device:=(p_payload->>'device_id')::uuid;
   select lab_id,retired_at into v_lab,v_retired from public.computers where device_id=v_device and lab_id=c.lab_id for update;
   if not found then raise exception 'Not found' using errcode='P0002'; end if;
   if v_retired is not null and p_action not in('history','policy_get','retire') then raise exception 'Device retired' using errcode='42501'; end if;
 end if;
 case p_action
 when 'history' then
   if not minion_private.uint(p_payload->'range_hours') or (p_payload->>'range_hours')::integer not in(1,6,24) then raise exception 'Invalid history window'; end if;
   select jsonb_build_object('points',coalesce(jsonb_agg(jsonb_build_object('at',at,'cpu_percent',cpu,'cpu_peak_percent',cpu_peak,'memory_used_bytes',memory_used,'memory_total_bytes',memory_total) order by at),'[]')) into v_result from (
     select date_trunc('minute',bucket_start) as at,
       sum((sample->>'cpu_avg_percent')::numeric*(sample->>'sample_count')::numeric)/nullif(sum(case when sample->>'cpu_avg_percent' is not null then (sample->>'sample_count')::numeric else 0 end),0) as cpu,
       max((sample->>'cpu_peak_percent')::numeric) as cpu_peak,
       round(sum((sample->>'memory_avg_bytes')::numeric*(sample->>'sample_count')::numeric)/sum((sample->>'sample_count')::numeric))::bigint as memory_used,
       max((sample->>'memory_total_bytes')::bigint) as memory_total
     from public.metric_history where device_id=v_device and lab_id=c.lab_id and bucket_start>=now()-make_interval(hours=>(p_payload->>'range_hours')::integer) and bucket_start<=now()
     group by date_trunc('minute',bucket_start) order by at desc limit 1440
   ) points;
 when 'grant' then
   if jsonb_typeof(p_payload->'scopes')<>'array' or jsonb_array_length(p_payload->'scopes') not between 1 and 5 or not minion_private.uint(p_payload->'ttl_secs') or (p_payload->>'ttl_secs')::integer not between 1 and 900 or p_jti is null then raise exception 'Invalid grant'; end if;
   if exists(select 1 from jsonb_array_elements(p_payload->'scopes') s where jsonb_typeof(s)<>'string') then raise exception 'Invalid grant scopes'; end if;
   select array_agg(s) into v_scopes from jsonb_array_elements_text(p_payload->'scopes') s;
   if cardinality(v_scopes)<>(select count(distinct s) from unnest(v_scopes) s) or not v_scopes<@array['telemetry:read','screen:view','session:lock','policy:write','audit:read'] then raise exception 'Invalid grant scopes'; end if;
   v_ttl:=(p_payload->>'ttl_secs')::integer;
   v_result:=public.minion_grant_material(c.actor_id,v_device,v_scopes,v_ttl,p_jti)||jsonb_build_object('actor_id',c.actor_id);
 when 'command' then
   if p_payload->>'kind' not in('lock','unlock') or p_payload->>'kind' is null then raise exception 'Invalid command'; end if;
   if p_payload->>'kind'='unlock' and (p_payload->'duration_secs'<>'null'::jsonb or p_payload->'message'<>'null'::jsonb) then raise exception 'Unlock takes no payload'; end if;
   if p_payload ? 'command_id' and (jsonb_typeof(p_payload->'command_id')<>'string' or p_payload->>'command_id'='00000000-0000-0000-0000-000000000000') then raise exception 'Invalid command ID'; end if;
   v_id:=public.minion_queue_command(v_device,p_payload->>'kind',case when p_payload->>'kind'='unlock' then 'null'::jsonb else jsonb_build_object('duration_secs',p_payload->'duration_secs','message',p_payload->'message') end,60,(p_payload->>'command_id')::uuid);
   select jsonb_build_object('command_id',command_id,'status',status,'expires_at',expires_at,'error',error) into v_result from public.device_commands where command_id=v_id;
 when 'command_status' then
   v_id:=(p_payload->>'command_id')::uuid;
   select device_id into v_device from public.device_commands where command_id=v_id and lab_id=c.lab_id for update;
   if not found then raise exception 'Not found' using errcode='P0002'; end if;
   update public.device_commands set status='expired',completed_at=now() where command_id=v_id and status='queued' and expires_at<=now();
   if found then perform minion_private.admin_audit(c,v_device,'command.expired','expired',jsonb_build_object('command_id',v_id)); end if;
   select jsonb_build_object('command_id',command_id,'status',status,'expires_at',expires_at,'error',error) into v_result from public.device_commands where command_id=v_id;
 when 'policy_get' then
   select jsonb_build_object('policy_id',policy_id,'version',version,'blocked_urls',blocked_urls,'allowed_urls',allowed_urls) into v_policy from public.website_policies where device_id=v_device and lab_id=c.lab_id;
   v_result:=jsonb_build_object('policy',v_policy);
 when 'policy_set' then
   v_policy:=p_payload->'policy';
   -- The established validator rejects unsupported filters, conflicts, and non-increasing versions.
   perform public.minion_set_website_policy(v_device,v_policy);
   update public.website_policies set blocked_urls=(select coalesce(jsonb_agg(minion_private.canonical_filter(r)),'[]') from jsonb_array_elements_text(v_policy->'blocked_urls') r),allowed_urls=(select coalesce(jsonb_agg(minion_private.canonical_filter(r)),'[]') from jsonb_array_elements_text(v_policy->'allowed_urls') r) where device_id=v_device;
   select jsonb_build_object('policy_id',policy_id,'version',version,'blocked_urls',blocked_urls,'allowed_urls',allowed_urls) into v_policy from public.website_policies where device_id=v_device;
   v_result:=jsonb_build_object('saved',true,'policy',v_policy);
 when 'retire' then
   if v_retired is null then
     perform public.minion_revoke_device(v_device);
     update public.device_commands set status='expired',completed_at=now() where device_id=v_device and status='queued';
     update public.alerts set resolved_at=coalesce(resolved_at,now()) where device_id=v_device and resolved_at is null;
   end if;
   v_result:=jsonb_build_object('retired',true);
 when 'acknowledge_alert' then
   v_id:=(p_payload->>'alert_id')::uuid;
   update public.alerts set acknowledged_at=coalesce(acknowledged_at,now()) where alert_id=v_id and lab_id=c.lab_id returning device_id into v_device;
   if not found then raise exception 'Not found' using errcode='P0002'; end if;
   perform minion_private.admin_audit(c,v_device,'alert.acknowledged','acknowledged',jsonb_build_object('alert_id',v_id));
   v_result:=jsonb_build_object('acknowledged',true);
 when 'create_fault' then
   if jsonb_typeof(p_payload->'summary')<>'string' or length(btrim(p_payload->>'summary')) not between 1 and 2000 or p_payload->>'summary'~'[[:cntrl:]]' then raise exception 'Invalid fault'; end if;
   insert into public.faults(device_id,lab_id,summary,created_by) values(v_device,c.lab_id,btrim(p_payload->>'summary'),c.actor_id) returning fault_id into v_id;
   perform minion_private.admin_audit(c,v_device,'fault.created','open',jsonb_build_object('fault_id',v_id));
   v_result:=jsonb_build_object('fault_id',v_id);
 when 'resolve_fault' then
   v_id:=(p_payload->>'fault_id')::uuid;
   if jsonb_typeof(p_payload->'notes')<>'string' or length(btrim(p_payload->>'notes')) not between 1 and 4000 or p_payload->>'notes'~'[[:cntrl:]]' then raise exception 'Invalid repair notes'; end if;
   select device_id into v_device from public.faults where fault_id=v_id and lab_id=c.lab_id for update;
   if not found then raise exception 'Not found' using errcode='P0002'; end if;
   update public.faults set status='resolved' where fault_id=v_id and status='open';
   if found then
     insert into public.repairs(fault_id,device_id,lab_id,notes,performed_by) values(v_id,v_device,c.lab_id,btrim(p_payload->>'notes'),c.actor_id);
     perform minion_private.admin_audit(c,v_device,'fault.resolved','resolved',jsonb_build_object('fault_id',v_id));
   end if;
   v_result:=jsonb_build_object('resolved',true);
 when 'schedule_maintenance' then
   if jsonb_typeof(p_payload->'summary')<>'string' or length(btrim(p_payload->>'summary')) not between 1 and 2000 or p_payload->>'summary'~'[[:cntrl:]]' or jsonb_typeof(p_payload->'due_at')<>'string' or (p_payload->>'due_at') !~ '^\d{4}-\d\d-\d\dT\d\d:\d\d:\d\d(\.\d{1,9})?(Z|[+-]\d\d:\d\d)$' then raise exception 'Invalid maintenance'; end if;
   insert into public.maintenance(device_id,lab_id,summary,due_at,created_by) values(v_device,c.lab_id,btrim(p_payload->>'summary'),(p_payload->>'due_at')::timestamptz,c.actor_id) returning maintenance_id into v_id;
   perform minion_private.admin_audit(c,v_device,'maintenance.scheduled','scheduled',jsonb_build_object('maintenance_id',v_id,'due_at',p_payload->'due_at'));
   v_result:=jsonb_build_object('maintenance_id',v_id);
 when 'complete_maintenance' then
   v_id:=(p_payload->>'maintenance_id')::uuid;
   select device_id into v_device from public.maintenance where maintenance_id=v_id and lab_id=c.lab_id for update;
   if not found then raise exception 'Not found' using errcode='P0002'; end if;
   update public.maintenance set completed_at=now() where maintenance_id=v_id and completed_at is null;
   if found then perform minion_private.admin_audit(c,v_device,'maintenance.completed','completed',jsonb_build_object('maintenance_id',v_id)); end if;
   v_result:=jsonb_build_object('completed',true);
 end case;
 return v_result;
end; $$;

-- Queue expiry is not proof that a LAN-applied command failed; accept the authenticated PC ledger result.
create or replace function public.minion_device_sync(p_token_hash text,p_payload jsonb) returns jsonb language plpgsql security definer set search_path='' as $$
declare c minion_private.device_credentials; v_lab uuid; e jsonb; v_now timestamptz:=clock_timestamp(); v_commands jsonb; v_policies jsonb;
begin
 if p_token_hash !~ '^[0-9a-f]{64}$' then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into c from minion_private.device_credentials where token_hash=decode(p_token_hash,'hex') and status='active' for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 if c.last_sync_at>v_now-interval '2 seconds' then raise exception 'Rate limit' using errcode='54000'; end if;
 if octet_length(p_payload::text)>1048576 or not minion_private.exact_keys(p_payload,array['schema_version','audit','command_results']) or (p_payload->'schema_version' is distinct from '1'::jsonb and p_payload->'schema_version' is distinct from '2'::jsonb) or jsonb_typeof(p_payload->'audit')<>'array' or jsonb_array_length(p_payload->'audit')>100 or jsonb_typeof(p_payload->'command_results')<>'array' or jsonb_array_length(p_payload->'command_results')>100 then raise exception 'Invalid sync'; end if;
 select lab_id into v_lab from public.computers where device_id=c.device_id;
 for e in select * from jsonb_array_elements(p_payload->'audit') loop
 if not minion_private.exact_keys(e,array['event_id','device_id','actor','action','occurred_at','command_id','outcome','details']) or (e->>'device_id')::uuid is distinct from c.device_id or jsonb_typeof(e->'actor')<>'string' or length(e->>'actor') not between 1 and 200 or (e->>'occurred_at')::timestamptz>v_now+interval '30 seconds' or (e->>'occurred_at')::timestamptz<v_now-interval '7 days' or octet_length((e->'details')::text)>8192 then raise exception 'Invalid audit'; end if;
 insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,command_id,outcome,details)
 values((e->>'event_id')::uuid,c.device_id,v_lab,'device:'||c.device_id::text,e->>'action',(e->>'occurred_at')::timestamptz,(e->>'command_id')::uuid,e->>'outcome',e->'details') on conflict do nothing;
 end loop;
 update public.device_commands set status='expired',completed_at=v_now where device_id=c.device_id and status='queued' and expires_at<=v_now;
 for e in select * from jsonb_array_elements(p_payload->'command_results') loop
 if not minion_private.exact_keys(e,array['command_id','status','error']) or e->>'status' not in ('applied','failed','expired') or not(e->'error'='null'::jsonb or (jsonb_typeof(e->'error')='string' and length(e->>'error')<=2000)) then raise exception 'Invalid command result'; end if;
 update public.device_commands set device_confirmed_at=v_now where device_id=c.device_id and command_id=(e->>'command_id')::uuid and device_confirmed_at is null;
 update public.device_commands set status=e->>'status',error=e->>'error',completed_at=v_now where device_id=c.device_id and command_id=(e->>'command_id')::uuid and status in('queued','expired') and (status,error) is distinct from (e->>'status',e->>'error');
 if found then
 insert into public.audit_events values(gen_random_uuid(),c.device_id,v_lab,'device:'||c.device_id::text,'command.result',v_now,v_now,(e->>'command_id')::uuid,e->>'status',jsonb_build_object('error',e->'error'));
 end if;
 end loop;
 -- Reserve reconciliation capacity so continuous live traffic cannot starve unseen expired UUIDs.
 -- The existing PC ledger returns a prior LAN result, or records an unseen expiry without executing it.
 -- Sync v1 clients cannot safely consume unseen expired commands; only sync v2 opts in.
 with live as materialized (
   select * from public.device_commands where device_id=c.device_id and status='queued' and expires_at>v_now order by issued_at,command_id limit 100
 ), expired as materialized (
   select * from public.device_commands where p_payload->'schema_version'='2'::jsonb and device_id=c.device_id and status='expired' and device_confirmed_at is null and expires_at>=v_now-interval '7 days'
   order by expires_at,command_id limit greatest(10,100-(select count(*) from live))
 ), delivery as (
   (select 0 as priority,kind,actor,command_id,issued_at,expires_at,payload from live order by issued_at,command_id limit (100-(select count(*) from expired)))
   union all select 1,kind,actor,command_id,issued_at,expires_at,payload from expired
 )
 select coalesce(jsonb_agg(jsonb_build_object('kind',kind,'actor',actor::text,'envelope',jsonb_build_object('command_id',command_id,'issued_at',issued_at,'expires_at',expires_at,'payload',payload)) order by priority,issued_at,command_id),'[]'::jsonb) into v_commands from delivery;
 select coalesce(jsonb_agg(jsonb_build_object('policy_id',policy_id,'version',version,'blocked_urls',blocked_urls,'allowed_urls',allowed_urls)),'[]'::jsonb) into v_policies from public.website_policies where device_id=c.device_id;
 update minion_private.device_credentials set last_sync_at=v_now where device_id=c.device_id;
 return jsonb_build_object('accepted',true,'audit_accepted',jsonb_array_length(p_payload->'audit'),'command_results_accepted',jsonb_array_length(p_payload->'command_results'),'commands',v_commands,'policies',v_policies,'server_received_at',v_now);
end; $$;


-- A command UUID remains a replay identity after queue/audit retention windows.
-- Deleting terminal rows would let an old client retry become a new live command.
create or replace function minion_private.maintenance_tick() returns void language plpgsql security definer set search_path='' as $$
begin
 insert into public.alerts(device_id,lab_id,kind) select device_id,lab_id,'missed_checkin' from public.computers where retired_at is null and coalesce(last_seen_at,enrolled_at)<now()-interval '2 minutes' on conflict(device_id,kind) where resolved_at is null do nothing;
 update public.device_commands set status='expired',completed_at=now() where status='queued' and expires_at<=now();
 delete from public.metric_history where (device_id,boot_id,first_sequence,last_sequence) in (select device_id,boot_id,first_sequence,last_sequence from public.metric_history where bucket_end<now()-interval '7 days' limit 10000);
 delete from public.metric_hourly where (device_id,hour_start) in (select device_id,hour_start from public.metric_hourly where hour_start<now()-interval '30 days' limit 10000);
 delete from minion_private.enrollment_codes where code_hash in(select code_hash from minion_private.enrollment_codes where expires_at<now()-interval '1 day' limit 1000);
 delete from public.audit_events where event_id in(select event_id from public.audit_events where received_at<now()-interval '90 days' limit 10000);
 delete from public.alerts where alert_id in(select alert_id from public.alerts where resolved_at<now()-interval '30 days' limit 10000);
end; $$;

revoke all on function public.minion_admin_api(text,text,jsonb,uuid),public.minion_device_sync(text,jsonb) from public,anon,authenticated;
grant execute on function public.minion_admin_api(text,text,jsonb,uuid),public.minion_device_sync(text,jsonb) to service_role;
commit;
