begin;

alter table public.computers add column tls_certificate_pem text
  check(tls_certificate_pem is null or (octet_length(tls_certificate_pem) between 64 and 16384 and tls_certificate_pem like '-----BEGIN CERTIFICATE-----%-----END CERTIFICATE-----' and tls_certificate_pem not like '%PRIVATE KEY%'));
alter table public.alerts add column acknowledged_at timestamptz;

create index metric_history_device_time on public.metric_history(device_id,bucket_start desc);
-- Keep the identity transaction private; the only registration entry point now requires a public certificate.
alter function public.minion_register_device(text,uuid,text,text,text) set schema minion_private;
alter function minion_private.minion_register_device(text,uuid,text,text,text) rename to register_device_identity;
revoke all on function minion_private.register_device_identity(text,uuid,text,text,text) from public,anon,authenticated,service_role;
create function public.minion_register_device(p_key_hash text,p_device uuid,p_name text,p_lan_secret text,p_token_hash text,p_tls_certificate_pem text)
returns jsonb language plpgsql security definer set search_path='' set statement_timeout='8s' as $$
declare result jsonb; cert text:=btrim(p_tls_certificate_pem);
begin
 if cert is null or octet_length(cert) not between 64 and 16384 or cert not like '-----BEGIN CERTIFICATE-----%-----END CERTIFICATE-----' or cert like '%PRIVATE KEY%' then raise exception 'Invalid public certificate'; end if;
 result:=minion_private.register_device_identity(p_key_hash,p_device,p_name,p_lan_secret,p_token_hash);
 update public.computers set tls_certificate_pem=cert where device_id=p_device;
 return result;
end; $$;

create table minion_private.admin_clients (
 client_id uuid primary key default gen_random_uuid(), lab_id uuid not null references public.labs,
 actor_id uuid not null references auth.users, instance_id uuid not null unique,
 token_hash bytea not null unique check(octet_length(token_hash)=32),
 recovery_hash bytea not null check(octet_length(recovery_hash)=32),
 created_at timestamptz not null default now(), rotated_at timestamptz not null default now(),
 revoked_at timestamptz, last_seen_at timestamptz
);
create table minion_private.admin_bootstrap_codes (
 code_hash bytea primary key check(octet_length(code_hash)=32), lab_id uuid not null references public.labs,
 actor_id uuid not null references auth.users, created_at timestamptz not null default now(),
 expires_at timestamptz not null, used_at timestamptz,
 client_id uuid unique references minion_private.admin_clients,
 retry_bucket timestamptz, retry_count integer not null default 0,
 check((used_at is null)=(client_id is null))
);
create table minion_private.admin_rate (
 client_id uuid primary key references minion_private.admin_clients on delete cascade,
 bucket_start timestamptz not null, request_count integer not null, mutation_count integer not null
);
create table minion_private.admin_security_events (
 event_id uuid primary key default gen_random_uuid(), client_id uuid references minion_private.admin_clients,
 lab_id uuid not null references public.labs, actor_id uuid not null references auth.users,
 action text not null, occurred_at timestamptz not null default now(), details jsonb not null default '{}'
);
create index on minion_private.admin_security_events(lab_id,occurred_at desc);
alter table minion_private.admin_clients enable row level security;
alter table minion_private.admin_bootstrap_codes enable row level security;
alter table minion_private.admin_rate enable row level security;
alter table minion_private.admin_security_events enable row level security;
revoke all on minion_private.admin_clients,minion_private.admin_bootstrap_codes,minion_private.admin_rate,minion_private.admin_security_events from public,anon,authenticated,service_role;

create function public.minion_create_admin_bootstrap(p_actor uuid,p_lab uuid,p_code_hash text,p_ttl_secs integer default 86400)
returns void language plpgsql security definer set search_path='' set statement_timeout='8s' as $$
begin
 if p_code_hash is null or p_code_hash !~ '^[0-9a-f]{64}$' or p_ttl_secs is null or p_ttl_secs not between 60 and 604800 then raise exception 'Invalid bootstrap'; end if;
 if not exists(select 1 from public.lab_memberships where user_id=p_actor and lab_id=p_lab and role='admin') then raise exception 'Forbidden' using errcode='42501'; end if;
 if exists(select 1 from minion_private.registration_keys where key_hash=decode(p_code_hash,'hex')) or exists(select 1 from minion_private.device_credentials where token_hash=decode(p_code_hash,'hex')) then raise exception 'Credentials must be independent'; end if;
 insert into minion_private.admin_bootstrap_codes(code_hash,lab_id,actor_id,expires_at) values(decode(p_code_hash,'hex'),p_lab,p_actor,now()+make_interval(secs=>p_ttl_secs));
 insert into minion_private.admin_security_events(lab_id,actor_id,action) values(p_lab,p_actor,'admin.bootstrap.created');
end; $$;

create function public.minion_admin_bootstrap(p_code_hash text,p_instance uuid,p_recovery_hash text,p_token_hash text)
returns jsonb language plpgsql security definer set search_path='' set statement_timeout='8s' as $$
declare b minion_private.admin_bootstrap_codes; c minion_private.admin_clients; bucket timestamptz:=date_trunc('minute',clock_timestamp());
begin
 if p_code_hash is null or p_recovery_hash is null or p_token_hash is null or p_instance is null or p_instance='00000000-0000-0000-0000-000000000000'::uuid or p_code_hash !~ '^[0-9a-f]{64}$' or p_recovery_hash !~ '^[0-9a-f]{64}$' or p_token_hash !~ '^[0-9a-f]{64}$' or p_code_hash=p_recovery_hash or p_token_hash in(p_code_hash,p_recovery_hash) then raise exception 'Unauthorized' using errcode='28000'; end if;
 select * into b from minion_private.admin_bootstrap_codes where code_hash=decode(p_code_hash,'hex') and expires_at>now() for update;
 if not found then raise exception 'Unauthorized' using errcode='28000'; end if;
 if not exists(select 1 from public.lab_memberships where user_id=b.actor_id and lab_id=b.lab_id and role='admin') then raise exception 'Forbidden' using errcode='42501'; end if;
 if exists(select 1 from minion_private.registration_keys where key_hash=decode(p_token_hash,'hex')) or exists(select 1 from minion_private.device_credentials where token_hash=decode(p_token_hash,'hex')) then raise exception 'Credentials must be independent'; end if;
 if b.client_id is not null then
   select * into c from minion_private.admin_clients where client_id=b.client_id for update;
   if c.revoked_at is not null or c.instance_id<>p_instance or c.recovery_hash<>decode(p_recovery_hash,'hex') then raise exception 'Unauthorized' using errcode='28000'; end if;
   if b.retry_bucket=bucket and b.retry_count>=30 then raise exception 'Rate limit' using errcode='54000'; end if;
   update minion_private.admin_clients set token_hash=decode(p_token_hash,'hex'),rotated_at=now() where client_id=c.client_id;
 else
   if exists(select 1 from minion_private.admin_clients where instance_id=p_instance) then raise exception 'Unauthorized' using errcode='28000'; end if;
   insert into minion_private.admin_clients(lab_id,actor_id,instance_id,token_hash,recovery_hash) values(b.lab_id,b.actor_id,p_instance,decode(p_token_hash,'hex'),decode(p_recovery_hash,'hex')) returning * into c;
 end if;
 update minion_private.admin_bootstrap_codes set client_id=c.client_id,used_at=coalesce(used_at,now()),retry_bucket=bucket,retry_count=case when retry_bucket=bucket then retry_count+1 else 1 end where code_hash=b.code_hash;
 insert into minion_private.admin_security_events(client_id,lab_id,actor_id,action) values(c.client_id,c.lab_id,c.actor_id,case when b.used_at is null then 'admin.bootstrap.claimed' else 'admin.token.rotated' end);
 return jsonb_build_object('client_id',c.client_id,'lab_id',c.lab_id,'lab_name',(select name from public.labs where lab_id=c.lab_id));
end; $$;

create function public.minion_revoke_admin_client(p_client uuid)
returns void language plpgsql security definer set search_path='' set statement_timeout='8s' as $$
declare c minion_private.admin_clients;
begin
 update minion_private.admin_clients set revoked_at=coalesce(revoked_at,now()) where client_id=p_client returning * into c;
 if not found then raise exception 'Not found' using errcode='P0002'; end if;
 insert into minion_private.admin_security_events(client_id,lab_id,actor_id,action) values(c.client_id,c.lab_id,c.actor_id,'admin.client.revoked');
end; $$;

create function minion_private.admin_keys(v jsonb,keys text[]) returns boolean language sql immutable set search_path='' as $$
 select coalesce(jsonb_typeof(v)='object' and array(select jsonb_object_keys(v) order by 1)=array(select unnest(keys) order by 1),false);
$$;
create function minion_private.admin_audit(p_client minion_private.admin_clients,p_device uuid,p_action text,p_outcome text,p_details jsonb default '{}')
returns void language sql set search_path='' as $$
 insert into public.audit_events(event_id,device_id,lab_id,actor,action,occurred_at,outcome,details)
 values(gen_random_uuid(),p_device,(p_client).lab_id,(p_client).actor_id::text,p_action,now(),p_outcome,p_details||jsonb_build_object('admin_client_id',(p_client).client_id));
$$;

create function public.minion_admin_api(p_token_hash text,p_action text,p_payload jsonb,p_jti uuid default null)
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
 when 'command' then v_keys:=array['device_id','kind','duration_secs','message'];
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
   v_id:=public.minion_queue_command(v_device,p_payload->>'kind',case when p_payload->>'kind'='unlock' then 'null'::jsonb else jsonb_build_object('duration_secs',p_payload->'duration_secs','message',p_payload->'message') end,60);
   select jsonb_build_object('command_id',command_id,'status',status,'expires_at',expires_at) into v_result from public.device_commands where command_id=v_id;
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

-- Retired PCs do not open new missed-checkin alerts. Existing telemetry/history is retained.
create or replace function minion_private.maintenance_tick() returns void language plpgsql security definer set search_path='' as $$
begin
 insert into public.alerts(device_id,lab_id,kind) select device_id,lab_id,'missed_checkin' from public.computers where retired_at is null and coalesce(last_seen_at,enrolled_at)<now()-interval '2 minutes' on conflict(device_id,kind) where resolved_at is null do nothing;
 update public.device_commands set status='expired',completed_at=now() where status='queued' and expires_at<=now();
 delete from public.metric_history where (device_id,boot_id,first_sequence,last_sequence) in (select device_id,boot_id,first_sequence,last_sequence from public.metric_history where bucket_end<now()-interval '7 days' limit 10000);
 delete from public.metric_hourly where (device_id,hour_start) in (select device_id,hour_start from public.metric_hourly where hour_start<now()-interval '30 days' limit 10000);
 delete from minion_private.enrollment_codes where code_hash in(select code_hash from minion_private.enrollment_codes where expires_at<now()-interval '1 day' limit 1000);
 delete from public.audit_events where event_id in(select event_id from public.audit_events where received_at<now()-interval '90 days' limit 10000);
 delete from public.device_commands where command_id in(select command_id from public.device_commands where expires_at<now()-interval '30 days' limit 10000);
 delete from public.alerts where alert_id in(select alert_id from public.alerts where resolved_at<now()-interval '30 days' limit 10000);
end; $$;

revoke all on function public.minion_register_device(text,uuid,text,text,text,text),public.minion_create_admin_bootstrap(uuid,uuid,text,integer),public.minion_admin_bootstrap(text,uuid,text,text),public.minion_revoke_admin_client(uuid),public.minion_admin_api(text,text,jsonb,uuid),minion_private.admin_keys(jsonb,text[]),minion_private.admin_audit(minion_private.admin_clients,uuid,text,text,jsonb) from public,anon,authenticated;
grant execute on function public.minion_register_device(text,uuid,text,text,text,text),public.minion_create_admin_bootstrap(uuid,uuid,text,integer),public.minion_admin_bootstrap(text,uuid,text,text),public.minion_revoke_admin_client(uuid),public.minion_admin_api(text,text,jsonb,uuid) to service_role;

-- The Auth user is created by the trusted provisioner before applying this migration.
insert into public.lab_memberships(user_id,lab_id,role) values('9e09c7b6-3dc5-45c4-b891-e87a59090514','75b0751c-697c-4c79-a1fd-81b31b28deec','admin') on conflict(user_id,lab_id) do update set role=excluded.role;
select public.minion_create_admin_bootstrap('9e09c7b6-3dc5-45c4-b891-e87a59090514','75b0751c-697c-4c79-a1fd-81b31b28deec','73116330c764a3ae34a09fe729d385886d1dc0b4bd4994841aef5dc50825d3cc',604800);
commit;
