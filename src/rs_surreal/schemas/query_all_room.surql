select value (select value refno.NAME from fn::subtree_depth(REFNO, 3, 3) where noun == 'FRMW' && refno.NAME != NONE) from (
select REFNO from SITE where NAME != NONE && string::contains(NAME,'ARCH'));
