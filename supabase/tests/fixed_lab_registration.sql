-- Run after the fixed-lab migration with ON_ERROR_STOP enabled. All changes roll back.
begin;
do $$
declare
  v_key text:='22e7806d3a266fb6953fb3b603e4e2adc6d72b24cbb6436cf139d4c0e36fe1ae';
  lab uuid:='75b0751c-697c-4c79-a1fd-81b31b28deec';
  d uuid:='aaaaaaaa-0000-4000-8000-000000000001';
  secret text:=encode(decode(repeat('1',64),'hex'),'base64');
  cert text:='-----BEGIN CERTIFICATE-----'||E'\n'||repeat('A',64)||E'\n-----END CERTIFICATE-----';
  result jsonb;
begin
  result:=public.minion_setup_health(v_key);
  if result->>'available'<>'true' or result->>'lab_id'<>lab::text then raise exception 'Fixed lab health did not validate configured lab'; end if;
  begin
    perform public.minion_register_device(v_key,d,'Fixed Test PC',secret,repeat('2',64),null);
    raise exception 'New registration omitted its public certificate';
  exception when raise_exception then if sqlerrm='New registration omitted its public certificate' then raise; end if; end;
  result:=public.minion_register_device(v_key,d,' Fixed Test PC ',secret,repeat('2',64),cert);
  if result->>'lab_id'<>lab::text or (select name from public.computers where device_id=d)<>'Fixed Test PC' then raise exception 'Fixed registration failed name trimming/lab binding'; end if;
  result:=public.minion_register_device(v_key,d,'Fixed Test PC',secret,repeat('3',64),cert);
  if result->>'device_id'<>d::text or (select token_hash from minion_private.device_credentials where device_id=d)<>decode(repeat('3',64),'hex') then raise exception 'Same identity retry did not rotate token'; end if;
  begin
    perform public.minion_register_device(v_key,d,'Fixed Test PC',encode(decode(repeat('4',64),'hex'),'base64'),repeat('5',64),cert);
    raise exception 'Different LAN secret claimed device';
  exception when invalid_authorization_specification then null; end;
  begin
    perform public.minion_register_device(v_key,'aaaaaaaa-0000-4000-8000-000000000002','fixed test pc',encode(decode(repeat('6',64),'hex'),'base64'),repeat('7',64),cert);
    raise exception 'Case-insensitive active-name duplicate accepted';
  exception when unique_violation then null; end;
  update minion_private.registration_rate set registration_count=30 where minion_private.registration_rate.key_hash=decode(v_key,'hex') and bucket_start=date_trunc('minute',clock_timestamp());
  if not found then insert into minion_private.registration_rate(key_hash,bucket_start,registration_count) values(decode(v_key,'hex'),date_trunc('minute',clock_timestamp()),30); end if;
  begin
    perform public.minion_register_device(v_key,'aaaaaaaa-0000-4000-8000-000000000003','Rate Limit PC',encode(decode(repeat('8',64),'hex'),'base64'),repeat('9',64),cert);
    raise exception 'Registration rate cap ignored';
  exception when program_limit_exceeded then null; end;
  update minion_private.registration_rate set health_count=120 where minion_private.registration_rate.key_hash=decode(v_key,'hex') and bucket_start=date_trunc('minute',clock_timestamp());
  if not found then insert into minion_private.registration_rate(key_hash,bucket_start,health_count) values(decode(v_key,'hex'),date_trunc('minute',clock_timestamp()),120); end if;
  begin perform public.minion_setup_health(v_key); raise exception 'Health rate cap ignored'; exception when program_limit_exceeded then null; end;
  if has_function_privilege('anon','public.minion_register_device(text,uuid,text,text,text,text)','EXECUTE') or has_function_privilege('authenticated','public.minion_register_device(text,uuid,text,text,text,text)','EXECUTE') or has_function_privilege('anon','public.minion_retire_own_device(text)','EXECUTE') then raise exception 'Device RPC exposed to anon/authenticated'; end if;
  result:=public.minion_retire_own_device(repeat('3',64));
  if result->>'retired'<>'true' or (select retired_at from public.computers where device_id=d) is null then raise exception 'Own retirement did not revoke and retire device'; end if;
  if (public.minion_retire_own_device(repeat('3',64))->>'retired')<>'true' then raise exception 'Retirement retry was not idempotent'; end if;
  begin
    perform public.minion_register_device(v_key,d,'Fixed Test PC',secret,repeat('a',64),cert);
    raise exception 'Retired device identity was reclaimed';
  exception when invalid_authorization_specification then null; end;
end $$;
rollback;
select 'Fixed-lab registration assertions completed; fixtures rolled back' as result;
