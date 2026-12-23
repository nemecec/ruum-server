-- People with an e-mail address: the values that a masked branch must replace with pseudonyms.
-- ruum:classes public.people.id=normal public.people.email=personal public.people.note=normal
create table people (
    id bigint generated always as identity primary key,
    email text not null,
    note text
);

insert into people (email, note)
select 'person' || g || '@example.test', 'note ' || g from generate_series(1, 20) g;
